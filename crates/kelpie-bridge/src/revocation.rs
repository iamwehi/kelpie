//! Revoked devices, kept in `revoked.json` next to the configuration.
//!
//! `kelpie-bridge devices revoke` removes a device's key from `authorized_keys`, so it cannot log
//! in again, and records it here. A running bridge reads the file every few seconds: it drops the
//! device's push subscription, ends its open event streams and terminals, and refuses its
//! requests (by the device id they carry, [`kelpie_proto::device_id`]). That last part matters
//! because sshd keeps a connection that is already open even after its key is removed.
//! Authorizing the key again lifts the revocation.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{devices::PairedDevice, push::Push};

/// How often a running bridge looks for new revocations.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// A revoked device, as recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedDevice {
    pub name: String,
    pub fingerprint: String,
    /// When it was revoked (Unix ms).
    pub revoked_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    /// By device id.
    #[serde(default)]
    devices: BTreeMap<String, RevokedDevice>,
}

/// Errors reading or updating `revoked.json`.
#[derive(Debug, thiserror::Error)]
#[error("cannot use {}: {message}", path.display())]
pub struct RevocationError {
    path: PathBuf,
    message: String,
}

/// The revoked devices recorded in `path`, by device id (none when it does not exist).
pub fn load(path: &Path) -> Result<BTreeMap<String, RevokedDevice>, RevocationError> {
    let error = |message: String| RevocationError {
        path: path.to_owned(),
        message,
    };
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Saved>(&text)
            .map(|saved| saved.devices)
            .map_err(|e| error(e.to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(error(e.to_string())),
    }
}

fn save(path: &Path, devices: BTreeMap<String, RevokedDevice>) -> Result<(), RevocationError> {
    let bytes = serde_json::to_vec_pretty(&Saved { devices }).expect("serializes");
    crate::files::write_private(path, &bytes).map_err(|e| RevocationError {
        path: path.to_owned(),
        message: e.to_string(),
    })
}

/// Records `device` as revoked.
pub fn add(path: &Path, device: &PairedDevice) -> Result<(), RevocationError> {
    let mut devices = load(path)?;
    devices.insert(
        device.device_id.clone(),
        RevokedDevice {
            name: device.name.clone(),
            fingerprint: device.fingerprint.clone(),
            revoked_ms: now_ms(),
        },
    );
    save(path, devices)
}

/// Lifts the revocation of the device with `fingerprint` (it was authorized again); returns
/// whether it was revoked.
pub fn lift(path: &Path, fingerprint: &str) -> Result<bool, RevocationError> {
    let mut devices = load(path)?;
    let before = devices.len();
    devices.retain(|_, d| d.fingerprint != fingerprint);
    if devices.len() == before {
        return Ok(false);
    }
    save(path, devices)?;
    Ok(true)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A running bridge's view of `revoked.json`.
#[derive(Debug, Default)]
pub(crate) struct Revocations {
    file: Option<PathBuf>,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    /// The file's modification time and size when last read.
    seen: Option<(SystemTime, u64)>,
    revoked: BTreeSet<String>,
    /// Long-lived responses (event streams, terminals) by device id, ended on revocation.
    open: HashMap<String, Vec<CancellationToken>>,
}

impl Revocations {
    /// Reads `file` (no revocations when `None`).
    pub(crate) fn new(file: Option<PathBuf>) -> Self {
        let revocations = Self {
            file,
            inner: Mutex::default(),
        };
        revocations.refresh();
        revocations
    }

    /// Whether requests from `device` are refused.
    pub(crate) fn is_revoked(&self, device: Option<&str>) -> bool {
        device.is_some_and(|d| self.inner.lock().expect("not poisoned").revoked.contains(d))
    }

    /// Every revoked device id.
    pub(crate) fn all(&self) -> Vec<String> {
        let inner = self.inner.lock().expect("not poisoned");
        inner.revoked.iter().cloned().collect()
    }

    /// A token for a long-lived response from `device`: cancelled with `parent`, or when the
    /// device is revoked.
    pub(crate) fn guard(
        &self,
        device: Option<&str>,
        parent: &CancellationToken,
    ) -> CancellationToken {
        let token = parent.child_token();
        if let Some(device) = device {
            let mut inner = self.inner.lock().expect("not poisoned");
            let open = inner.open.entry(device.to_owned()).or_default();
            open.retain(|t| !t.is_cancelled());
            open.push(token.clone());
        }
        token
    }

    /// Reads the file again if it changed; ends the open responses of newly revoked devices and
    /// returns their ids. An unreadable file keeps the devices revoked so far.
    pub(crate) fn refresh(&self) -> Vec<String> {
        let Some(file) = &self.file else {
            return Vec::new();
        };
        let seen = std::fs::metadata(file)
            .ok()
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        let mut inner = self.inner.lock().expect("not poisoned");
        if seen == inner.seen {
            return Vec::new();
        }
        let devices = match load(file) {
            Ok(devices) => devices,
            Err(error) => {
                tracing::warn!(%error, "keeping the devices revoked so far");
                return Vec::new();
            }
        };
        inner.seen = seen;
        let now: BTreeSet<String> = devices.into_keys().collect();
        let added: Vec<String> = now.difference(&inner.revoked).cloned().collect();
        for device in &added {
            for token in inner.open.remove(device).unwrap_or_default() {
                token.cancel();
            }
        }
        inner.revoked = now;
        added
    }
}

/// Applies revocations until `shutdown`: drops the push subscriptions of revoked devices (those
/// revoked while the bridge was stopped too) and ends their open responses.
pub(crate) async fn watch(
    revocations: Arc<Revocations>,
    push: Option<Arc<Push>>,
    shutdown: CancellationToken,
) {
    let mut revoked = revocations.all();
    loop {
        for device in revoked {
            tracing::info!(device, "device revoked");
            if let Some(push) = &push {
                match push.remove_revoked(&device).await {
                    Ok(true) => {
                        tracing::info!(device, "push subscription of a revoked device removed")
                    }
                    Ok(false) => {}
                    Err(error) => tracing::warn!(device, %error, "cannot remove push subscription"),
                }
            }
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(CHECK_EVERY) => {}
        }
        revoked = revocations.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, n: u8) -> PairedDevice {
        PairedDevice {
            name: name.into(),
            fingerprint: format!("SHA256:{n}abcdefghijklmnopqrstuvwxyz"),
            device_id: format!("{n}abcdefghijklmno"),
        }
    }

    #[test]
    fn records_lifts_and_is_seen_by_a_running_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("revoked.json");
        let revocations = Revocations::new(Some(path.clone()));
        assert!(!revocations.is_revoked(Some("1abcdefghijklmno")));
        let shutdown = CancellationToken::new();
        let stream = revocations.guard(Some("1abcdefghijklmno"), &shutdown);
        let other = revocations.guard(Some("2abcdefghijklmno"), &shutdown);
        let anonymous = revocations.guard(None, &shutdown);

        add(&path, &device("phone", 1)).unwrap();
        assert_eq!(revocations.refresh(), ["1abcdefghijklmno"]);
        assert!(revocations.is_revoked(Some("1abcdefghijklmno")));
        assert!(!revocations.is_revoked(Some("2abcdefghijklmno")));
        assert!(!revocations.is_revoked(None));
        assert!(stream.is_cancelled());
        assert!(!other.is_cancelled() && !anonymous.is_cancelled());
        // Unchanged file: nothing new.
        assert!(revocations.refresh().is_empty());

        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&path).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        let saved = load(&path).unwrap();
        assert_eq!(saved["1abcdefghijklmno"].name, "phone");

        // Paired again: no longer refused.
        assert!(lift(&path, "SHA256:1abcdefghijklmnopqrstuvwxyz").unwrap());
        assert!(!lift(&path, "SHA256:1abcdefghijklmnopqrstuvwxyz").unwrap());
        // A rewrite within the same timestamp tick still differs in size.
        revocations.refresh();
        assert!(!revocations.is_revoked(Some("1abcdefghijklmno")));
        shutdown.cancel();
        assert!(other.is_cancelled());
    }

    #[test]
    fn a_broken_file_keeps_earlier_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("revoked.json");
        add(&path, &device("phone", 1)).unwrap();
        let revocations = Revocations::new(Some(path.clone()));
        assert!(revocations.is_revoked(Some("1abcdefghijklmno")));
        std::fs::write(&path, "{ not json").unwrap();
        assert!(revocations.refresh().is_empty());
        assert!(revocations.is_revoked(Some("1abcdefghijklmno")));
        assert!(!Revocations::new(None).is_revoked(Some("1abcdefghijklmno")));
    }
}
