//! Runs the bridge: herdr sync plus the API on its unix socket.

use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use kelpie_proto::HerdrStatus;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use crate::{
    api::{self, AppState, Identity},
    backend::{Backend, BackendTarget},
    config::{Config, ConfigError},
    push::{self, Push, PushPolicy},
    revocation::{self, Revocations},
    sessions::SessionPolicy,
    state::{Store, system_clock},
    sync,
    terminal::TerminalPolicy,
    transcript::TranscriptPolicy,
    uploads::{UploadPolicy, Uploads},
};

/// Everything needed to run a bridge.
#[derive(Debug)]
pub struct BridgeOptions {
    pub host_id: String,
    pub host_label: String,
    /// Where agents come from: herdr's or herdr-core's socket.
    pub backend: BackendTarget,
    /// Where to serve the API.
    pub api_socket: PathBuf,
    /// Events retained for resuming clients.
    pub event_buffer: usize,
    /// Which agents the app may start.
    pub sessions: SessionPolicy,
    /// Whether and how large files the app may send.
    pub uploads: UploadPolicy,
    /// Whether the app may read agents' transcripts, and where they are.
    pub transcripts: TranscriptPolicy,
    /// Whether and when the app is notified.
    pub push: PushPolicy,
    /// Whether the app may attach to terminals, and how.
    pub terminal: TerminalPolicy,
    /// Revoked devices (`revoked.json`), whose requests are refused; `None`: no revocations.
    pub revoked_file: Option<PathBuf>,
}

/// Errors starting or running the bridge.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// Bad or missing configuration.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The backend's socket could not be located.
    #[error(
        "cannot locate herdr's or herdr-core's socket (no home directory); set [herdr] socket or \
         [herdr_core] socket in the config"
    )]
    NoHerdrSocket,
    /// Another bridge already serves the socket.
    #[error("another kelpie-bridge is already listening on {0}")]
    InUse(PathBuf),
    /// Something that is not a socket occupies the path.
    #[error("{0} exists and is not a socket; refusing to replace it")]
    NotASocket(PathBuf),
    /// Socket setup failed.
    #[error("cannot listen on {path}: {source}")]
    Listen { path: PathBuf, source: io::Error },
}

impl BridgeOptions {
    /// Options from a configuration loaded from `config_path` (push state is kept next to it).
    pub fn from_config(config: &Config, config_path: &Path) -> Result<Self, ServeError> {
        let backend = BackendTarget::from_config(config).ok_or(ServeError::NoHerdrSocket)?;
        Ok(Self {
            host_id: config.host_id.clone(),
            host_label: config.host_label.clone(),
            api_socket: config.socket_path()?,
            event_buffer: config.api.event_buffer,
            sessions: SessionPolicy::from_config(&config.sessions)
                .with_shells_file(Config::shells_path(config_path)),
            uploads: UploadPolicy::from_config(&config.uploads),
            transcripts: TranscriptPolicy::from_config(&config.transcripts),
            push: PushPolicy::from_config(&config.push, Config::push_state_path(config_path)),
            terminal: TerminalPolicy::from_config(config, &backend),
            revoked_file: Some(Config::revoked_path(config_path)),
            backend,
        })
    }
}

/// Runs until `shutdown` is cancelled, then removes the socket.
pub async fn run(options: BridgeOptions, shutdown: CancellationToken) -> Result<(), ServeError> {
    let listener = bind(&options.api_socket)?;
    tracing::info!(
        socket = %options.api_socket.display(),
        backend = options.backend.name(),
        backend_socket = %options.backend.socket().display(),
        "kelpie-bridge listening"
    );

    let store = Arc::new(Store::new(options.event_buffer, system_clock()));
    if let Some(file) = options.sessions.shells_file() {
        store.keep_shells_in(file.to_owned());
    }
    store.set_herdr(HerdrStatus {
        connected: false,
        version: None,
        error: Some("connecting".into()),
        server: Some(options.backend.name().into()),
    });
    let herdr = Backend::new(&options.backend);
    let sync = tokio::spawn(sync::run(
        herdr.clone(),
        store.clone(),
        options.transcripts.nanocode_home(),
        shutdown.clone(),
    ));
    // Push trouble (a corrupt state file, no TLS) leaves the rest of the bridge working.
    let push = match Push::open(options.push, &options.host_id, &options.host_label) {
        Ok(push) => push,
        Err(error) => {
            tracing::error!(%error, "push notifications are unavailable");
            None
        }
    };
    let watcher = push.clone().map(|push| {
        tokio::spawn(push::watch(
            store.clone(),
            herdr.clone(),
            push,
            shutdown.clone(),
        ))
    });
    let revocations = Arc::new(Revocations::new(options.revoked_file));
    let revoker = tokio::spawn(revocation::watch(
        revocations.clone(),
        push.clone(),
        shutdown.clone(),
    ));
    let identity = Arc::new(Identity {
        host_id: options.host_id,
        host_label: options.host_label,
    });
    let app = api::router(AppState {
        store,
        identity,
        herdr,
        sessions: Arc::new(options.sessions),
        uploads: Arc::new(Uploads::new(options.uploads)),
        transcripts: Arc::new(options.transcripts),
        terminal: Arc::new(options.terminal),
        push,
        revocations,
        shutdown: shutdown.clone(),
    });

    let served = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .await;
    shutdown.cancel();
    let _ = sync.await;
    let _ = revoker.await;
    if let Some(watcher) = watcher {
        let _ = watcher.await;
    }
    let _ = fs::remove_file(&options.api_socket);
    served.map_err(|source| ServeError::Listen {
        path: options.api_socket,
        source,
    })
}

/// Binds the API socket: parent directory 0700, socket 0600. A stale socket left by a crashed
/// bridge is replaced; a live one is not.
fn bind(path: &Path) -> Result<UnixListener, ServeError> {
    let listen_err = |source| ServeError::Listen {
        path: path.to_owned(),
        source,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(listen_err)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(listen_err)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Err(ServeError::NotASocket(path.to_owned()));
        }
        Ok(_) => match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => return Err(ServeError::InUse(path.to_owned())),
            Err(_) => fs::remove_file(path).map_err(listen_err)?,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(listen_err(e)),
    }
    let listener = UnixListener::bind(path).map_err(listen_err)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(listen_err)?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_sets_permissions_and_handles_stale_and_live_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run").join("bridge.sock");
        let live = bind(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(matches!(bind(&path), Err(ServeError::InUse(_))));
        drop(live); // leaves a stale socket file behind
        bind(&path).unwrap();

        let file = dir.path().join("plain");
        fs::write(&file, "x").unwrap();
        assert!(matches!(bind(&file), Err(ServeError::NotASocket(_))));
    }
}
