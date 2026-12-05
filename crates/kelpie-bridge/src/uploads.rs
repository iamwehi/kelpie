//! Files sent from the app in chunks (`/v1/uploads`, see [`kelpie_proto::NewUpload`]), so an agent
//! can be pointed at them.
//!
//! They are saved in a private directory under the system's temporary directory
//! (`kelpie-uploads-<uid>`, mode 0700), which the OS cleans up eventually; the bridge also removes
//! files older than [`RETENTION`]. A file being received is a `.part` file, renamed when finished.
//! Names are reduced to safe ASCII and get a random prefix, so an upload never replaces another
//! file.

use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use axum::body::Bytes;
use kelpie_proto::{NewUpload, UploadProgress, UploadStarted, Uploaded};
use rand::RngExt;

use crate::config::UploadsConfig;

/// Finished uploads older than this are removed when a new one starts.
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Default size limit.
pub const DEFAULT_MAX_BYTES: u64 = 25 * 1024 * 1024;
/// Largest chunk accepted.
pub const CHUNK_BYTES: u64 = 1024 * 1024;
/// An upload that receives nothing for this long is abandoned.
pub const IDLE: Duration = Duration::from_secs(60 * 60);
/// Uploads in progress at once.
const MAX_PENDING: usize = 8;
const MAX_NAME: usize = 100;
const PART: &str = ".part";

/// Whether the app may upload files, where they go and how large they may be.
#[derive(Debug, Clone)]
pub struct UploadPolicy {
    /// `None`: uploads are off.
    dir: Option<PathBuf>,
    max_bytes: u64,
    idle: Duration,
}

impl Default for UploadPolicy {
    /// On, in `kelpie-uploads-<uid>` under the temporary directory, up to [`DEFAULT_MAX_BYTES`].
    fn default() -> Self {
        Self::in_dir(default_dir(), DEFAULT_MAX_BYTES)
    }
}

impl UploadPolicy {
    pub fn from_config(config: &UploadsConfig) -> Self {
        if !config.enabled {
            return Self::disabled();
        }
        Self::in_dir(default_dir(), config.max_mb.saturating_mul(1024 * 1024))
    }

    pub fn disabled() -> Self {
        Self {
            dir: None,
            max_bytes: 0,
            idle: IDLE,
        }
    }

    /// Uploads saved in `dir` (tests use their own).
    pub fn in_dir(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            dir: Some(dir.into()),
            max_bytes,
            idle: IDLE,
        }
    }

    /// The same policy abandoning idle uploads after `idle` (tests use a short one).
    pub fn with_idle(self, idle: Duration) -> Self {
        Self { idle, ..self }
    }

    pub fn enabled(&self) -> bool {
        self.dir.is_some() && self.max_bytes > 0
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

fn default_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "kelpie-uploads-{}",
        rustix::process::getuid().as_raw()
    ))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum UploadError {
    #[error("uploading files is turned off on this host")]
    Disabled,
    #[error("the file is empty")]
    Empty,
    #[error("the file is larger than this host accepts ({max} bytes)")]
    TooLarge { max: u64 },
    #[error("chunks are limited to {CHUNK_BYTES} bytes")]
    ChunkTooLarge,
    #[error("too many uploads in progress; finish or cancel one first")]
    TooMany,
    #[error("no such upload (it may have been idle too long)")]
    NotFound,
    #[error("another chunk of this upload is being received")]
    Busy,
    #[error("expected the chunk at offset {received}")]
    WrongOffset { received: u64 },
    #[error("received {received} bytes but the file was announced as {size} bytes")]
    SizeMismatch { received: u64, size: u64 },
    #[error("{0} is not a private directory of this user; refusing to save uploads there")]
    UnsafeDir(PathBuf),
    #[error("cannot save the file: {0}")]
    Io(#[from] io::Error),
}

/// A file being received.
#[derive(Debug)]
struct Partial {
    part: PathBuf,
    size: Option<u64>,
    received: u64,
    touched: Instant,
}

/// Uploads in progress.
#[derive(Debug)]
pub(crate) struct Uploads {
    policy: UploadPolicy,
    pending: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Partial>>>>,
}

impl Uploads {
    pub(crate) fn new(policy: UploadPolicy) -> Self {
        Self {
            policy,
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn policy(&self) -> &UploadPolicy {
        &self.policy
    }

    fn dir(&self) -> Result<&Path, UploadError> {
        match &self.policy.dir {
            Some(dir) if self.policy.enabled() => Ok(dir),
            _ => Err(UploadError::Disabled),
        }
    }

    fn get(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<Partial>>, UploadError> {
        self.pending
            .lock()
            .expect("uploads lock")
            .get(id)
            .cloned()
            .ok_or(UploadError::NotFound)
    }

    /// Creates the `.part` file of a new upload.
    pub(crate) async fn start(&self, request: NewUpload) -> Result<UploadStarted, UploadError> {
        let dir = self.dir()?.to_owned();
        if request.size == Some(0) {
            return Err(UploadError::Empty);
        }
        if request.size.is_some_and(|s| s > self.policy.max_bytes) {
            return Err(UploadError::TooLarge {
                max: self.policy.max_bytes,
            });
        }
        self.sweep();
        if self.pending.lock().expect("uploads lock").len() >= MAX_PENDING {
            return Err(UploadError::TooMany);
        }
        let name = safe_name(&request.name);
        let idle = self.policy.idle;
        let part = blocking(move || {
            private_dir(&dir)?;
            prune(&dir, SystemTime::now(), idle);
            create_part(&dir, &name)
        })
        .await?;
        let upload_id: String = rand::rng()
            .random::<[u8; 16]>()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let partial = Partial {
            part,
            size: request.size,
            received: 0,
            touched: Instant::now(),
        };
        self.pending.lock().expect("uploads lock").insert(
            upload_id.clone(),
            Arc::new(tokio::sync::Mutex::new(partial)),
        );
        Ok(UploadStarted {
            upload_id,
            chunk_bytes: CHUNK_BYTES,
        })
    }

    /// Appends `data` at `offset`, which must be where the last chunk ended.
    pub(crate) async fn chunk(
        &self,
        id: &str,
        offset: u64,
        data: Bytes,
    ) -> Result<UploadProgress, UploadError> {
        let upload = self.get(id)?;
        let mut partial = upload.try_lock().map_err(|_| UploadError::Busy)?;
        if offset != partial.received {
            return Err(UploadError::WrongOffset {
                received: partial.received,
            });
        }
        if data.len() as u64 > CHUNK_BYTES {
            return Err(UploadError::ChunkTooLarge);
        }
        let end = partial.received + data.len() as u64;
        if end > self.policy.max_bytes {
            return Err(UploadError::TooLarge {
                max: self.policy.max_bytes,
            });
        }
        if let Some(size) = partial.size.filter(|&size| end > size) {
            return Err(UploadError::SizeMismatch {
                received: end,
                size,
            });
        }
        let part = partial.part.clone();
        blocking(move || {
            let mut file = fs::OpenOptions::new().append(true).open(&part)?;
            file.write_all(&data)?;
            Ok(())
        })
        .await?;
        partial.received = end;
        partial.touched = Instant::now();
        Ok(UploadProgress { received: end })
    }

    /// How much of an upload has arrived.
    pub(crate) async fn progress(&self, id: &str) -> Result<UploadProgress, UploadError> {
        let upload = self.get(id)?;
        let partial = upload.lock().await;
        Ok(UploadProgress {
            received: partial.received,
        })
    }

    /// Moves the finished file into place.
    pub(crate) async fn finish(&self, id: &str) -> Result<Uploaded, UploadError> {
        let upload = self.get(id)?;
        let partial = upload.try_lock().map_err(|_| UploadError::Busy)?;
        if let Some(size) = partial.size.filter(|&size| size != partial.received) {
            return Err(UploadError::SizeMismatch {
                received: partial.received,
                size,
            });
        }
        if partial.received == 0 {
            return Err(UploadError::Empty);
        }
        let part = partial.part.clone();
        let done = part.with_file_name(
            part.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(PART))
                .expect("part files end in .part"),
        );
        let path = done.clone();
        blocking(move || {
            // Never replaces a file: linking fails if the name is taken.
            fs::hard_link(&part, &done)?;
            fs::remove_file(&part)?;
            Ok(())
        })
        .await?;
        let size = partial.received;
        drop(partial);
        self.pending.lock().expect("uploads lock").remove(id);
        // Never log the name or the contents.
        tracing::info!(bytes = size, "upload saved");
        Ok(Uploaded {
            path: path.to_string_lossy().into_owned(),
            size,
        })
    }

    /// Abandons an upload and removes what arrived.
    pub(crate) async fn cancel(&self, id: &str) -> Result<(), UploadError> {
        let upload = self
            .pending
            .lock()
            .expect("uploads lock")
            .remove(id)
            .ok_or(UploadError::NotFound)?;
        let part = upload.lock().await.part.clone();
        let _ = fs::remove_file(part);
        Ok(())
    }

    /// Abandons uploads idle for longer than the policy allows.
    fn sweep(&self) {
        let idle = self.policy.idle;
        let mut pending = self.pending.lock().expect("uploads lock");
        pending.retain(|_, upload| {
            let Ok(partial) = upload.try_lock() else {
                return true;
            };
            let expired = partial.touched.elapsed() > idle;
            if expired {
                let _ = fs::remove_file(&partial.part);
            }
            !expired
        });
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, UploadError> + Send + 'static,
) -> Result<T, UploadError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| UploadError::Io(io::Error::other(e)))?
}

/// Creates `dir` (0700) if needed and checks that it is a real directory owned by this user and
/// closed to others: the temporary directory may be shared with other users.
fn private_dir(dir: &Path) -> Result<(), UploadError> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(dir)?;
    let private = meta.file_type().is_dir()
        && meta.uid() == rustix::process::getuid().as_raw()
        && meta.permissions().mode() & 0o077 == 0;
    if private {
        Ok(())
    } else {
        Err(UploadError::UnsafeDir(dir.to_owned()))
    }
}

/// Removes finished uploads older than [`RETENTION`] and `.part` files older than `idle` (left by
/// a bridge that stopped mid-upload); failures are ignored.
fn prune(dir: &Path, now: SystemTime, idle: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let Some(age) = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
        else {
            continue;
        };
        let partial = entry.file_name().to_string_lossy().ends_with(PART);
        let limit = if partial { idle } else { RETENTION };
        if meta.file_type().is_file() && age > limit {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Creates an empty `<random>-<name>.part` (0600), never replacing a file.
fn create_part(dir: &Path, name: &str) -> Result<PathBuf, UploadError> {
    loop {
        let path = dir.join(format!("{:08x}-{name}{PART}", rand::rng().random::<u32>()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

/// The last path component of `name`, in ASCII letters, digits, `.`, `-` and `_` (anything else
/// becomes `_`), without leading dots, at most [`MAX_NAME`] bytes keeping the extension.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let (stem, ext) = match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (base, ""),
    };
    let mut ext: String = ext
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    if !ext.is_empty() {
        ext.insert(0, '.');
    }
    let mut clean = String::with_capacity(stem.len());
    for c in stem.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
            c
        } else {
            '_'
        };
        if !(c == '_' && clean.ends_with('_')) {
            clean.push(c);
        }
    }
    let stem = clean.trim_matches(['.', '_']);
    let stem = if stem.is_empty() { "upload" } else { stem };
    let stem = &stem[..stem.len().min(MAX_NAME - ext.len())];
    format!("{stem}{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_upload(name: &str, size: Option<u64>) -> NewUpload {
        NewUpload {
            name: name.into(),
            size,
        }
    }

    async fn send(uploads: &Uploads, name: &str, data: &[u8]) -> Result<Uploaded, UploadError> {
        let id = uploads
            .start(new_upload(name, Some(data.len() as u64)))
            .await?
            .upload_id;
        let mut offset = 0;
        for chunk in data.chunks(CHUNK_BYTES as usize) {
            offset = uploads
                .chunk(&id, offset, Bytes::copy_from_slice(chunk))
                .await?
                .received;
        }
        uploads.finish(&id).await
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(
            safe_name("Screenshot 2026-12-05.png"),
            "Screenshot_2026-12-05.png"
        );
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\Users\\x\\a b.txt"), "a_b.txt");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("截图.png"), "upload.png");
        assert_eq!(safe_name("日志 (1).log"), "1.log");
        assert_eq!(safe_name("a.tar.gz"), "a.tar.gz");
        assert_eq!(safe_name(""), "upload");
        assert_eq!(safe_name("../"), "upload");
        let long = format!("{}.jpeg", "a".repeat(300));
        let short = safe_name(&long);
        assert_eq!(short.len(), MAX_NAME);
        assert!(short.ends_with("a.jpeg"), "{short}");
    }

    #[tokio::test]
    async fn chunks_make_a_private_file_with_a_unique_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("up");
        let uploads = Uploads::new(UploadPolicy::in_dir(&dir, 10 * CHUNK_BYTES));
        let data: Vec<u8> = (0..CHUNK_BYTES * 2 + 5).map(|i| i as u8).collect();
        let a = send(&uploads, "shot.png", &data).await.unwrap();
        let b = send(&uploads, "shot.png", b"two").await.unwrap();
        assert_ne!(a.path, b.path);
        assert!(a.path.ends_with("-shot.png"), "{}", a.path);
        assert_eq!(fs::read(&a.path).unwrap(), data);
        assert_eq!(a.size, data.len() as u64);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(Path::new(&a.path)), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert!(files(&dir).iter().all(|n| !n.ends_with(PART)));
        assert!(uploads.pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_resent_or_skipped_chunk_is_refused_with_the_offset_to_use() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = Uploads::new(UploadPolicy::in_dir(tmp.path().join("up"), 1024));
        let id = uploads
            .start(new_upload("a.txt", None))
            .await
            .unwrap()
            .upload_id;
        uploads.chunk(&id, 0, "abc".into()).await.unwrap();
        for offset in [0, 5] {
            assert!(matches!(
                uploads.chunk(&id, offset, "x".into()).await,
                Err(UploadError::WrongOffset { received: 3 })
            ));
        }
        assert_eq!(uploads.progress(&id).await.unwrap().received, 3);
        uploads.chunk(&id, 3, "def".into()).await.unwrap();
        let done = uploads.finish(&id).await.unwrap();
        assert_eq!(fs::read(done.path).unwrap(), b"abcdef");
        assert!(matches!(
            uploads.progress(&id).await,
            Err(UploadError::NotFound)
        ));
    }

    #[tokio::test]
    async fn sizes_are_enforced() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = Uploads::new(UploadPolicy::in_dir(tmp.path().join("up"), 4));
        assert!(matches!(
            uploads.start(new_upload("x", Some(5))).await,
            Err(UploadError::TooLarge { max: 4 })
        ));
        assert!(matches!(
            uploads.start(new_upload("x", Some(0))).await,
            Err(UploadError::Empty)
        ));
        // Unknown size: the limit applies as chunks arrive.
        let id = uploads
            .start(new_upload("x", None))
            .await
            .unwrap()
            .upload_id;
        assert!(matches!(uploads.finish(&id).await, Err(UploadError::Empty)));
        uploads.chunk(&id, 0, "123".into()).await.unwrap();
        assert!(matches!(
            uploads.chunk(&id, 3, "45".into()).await,
            Err(UploadError::TooLarge { max: 4 })
        ));
        // Announced size: neither more nor less.
        let id = uploads
            .start(new_upload("y", Some(3)))
            .await
            .unwrap()
            .upload_id;
        uploads.chunk(&id, 0, "12".into()).await.unwrap();
        assert!(matches!(
            uploads.finish(&id).await,
            Err(UploadError::SizeMismatch {
                received: 2,
                size: 3
            })
        ));
        assert!(matches!(
            uploads.chunk(&id, 2, "34".into()).await,
            Err(UploadError::SizeMismatch { .. })
        ));
    }

    #[tokio::test]
    async fn cancelled_and_idle_uploads_leave_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("up");
        let uploads =
            Uploads::new(UploadPolicy::in_dir(&dir, 1024).with_idle(Duration::from_millis(50)));
        let id = uploads
            .start(new_upload("a", None))
            .await
            .unwrap()
            .upload_id;
        uploads.chunk(&id, 0, "abc".into()).await.unwrap();
        uploads.cancel(&id).await.unwrap();
        assert!(files(&dir).is_empty());
        assert!(matches!(
            uploads.cancel(&id).await,
            Err(UploadError::NotFound)
        ));

        let idle = uploads
            .start(new_upload("b", None))
            .await
            .unwrap()
            .upload_id;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let fresh = uploads
            .start(new_upload("c", None))
            .await
            .unwrap()
            .upload_id;
        assert!(matches!(
            uploads.chunk(&idle, 0, "x".into()).await,
            Err(UploadError::NotFound)
        ));
        uploads.chunk(&fresh, 0, "x".into()).await.unwrap();
        assert_eq!(files(&dir).len(), 1);
    }

    #[tokio::test]
    async fn uploads_in_progress_are_limited() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = Uploads::new(UploadPolicy::in_dir(tmp.path().join("up"), 1024));
        for _ in 0..MAX_PENDING {
            uploads.start(new_upload("a", None)).await.unwrap();
        }
        assert!(matches!(
            uploads.start(new_upload("a", None)).await,
            Err(UploadError::TooMany)
        ));
        assert!(matches!(
            Uploads::new(UploadPolicy::disabled())
                .start(new_upload("a", None))
                .await,
            Err(UploadError::Disabled)
        ));
    }

    #[tokio::test]
    async fn refuses_a_directory_others_can_enter_or_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            send(&Uploads::new(UploadPolicy::in_dir(&open, 1024)), "x", b"1").await,
            Err(UploadError::UnsafeDir(_))
        ));

        let target = tmp.path().join("target");
        fs::DirBuilder::new().mode(0o700).create(&target).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(
            send(&Uploads::new(UploadPolicy::in_dir(&link, 1024)), "x", b"1").await,
            Err(UploadError::UnsafeDir(_))
        ));
        assert!(files(&target).is_empty());
    }

    #[test]
    fn old_files_and_stale_parts_are_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let done = tmp.path().join("old.png");
        let part = tmp.path().join("old.png.part");
        fs::write(&done, "x").unwrap();
        fs::write(&part, "x").unwrap();
        let now = SystemTime::now();
        prune(tmp.path(), now + IDLE / 2, IDLE);
        assert!(done.exists() && part.exists());
        prune(tmp.path(), now + IDLE * 2, IDLE);
        assert!(done.exists() && !part.exists());
        prune(tmp.path(), now + RETENTION * 2, IDLE);
        assert!(!done.exists());
    }
}
