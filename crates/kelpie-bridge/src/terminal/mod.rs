//! The live terminal: `GET /v1/panes/{id}/terminal` upgrades to a WebSocket that carries a
//! pseudo-terminal running `herdr terminal attach <terminal_id>` (`docs/VERIFY.md` §1.6–1.7), or
//! `hc attach <terminal>` on herdr-core.
//!
//! Binary frames are the terminal's bytes in both directions; text frames are
//! [`TerminalControl`] messages. The bridge never looks at, or logs, what passes through.

mod pty;

use std::{ffi::OsString, process::ExitStatus, sync::Arc, time::Duration};

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use futures_util::{SinkExt, StreamExt};
use kelpie_herdr::{hc, socket};
use kelpie_proto::{TERMINAL_COLS, TERMINAL_ROWS, TerminalControl};
use tokio::{
    process::Child,
    sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError},
};
use tokio_util::sync::CancellationToken;

use crate::{
    backend::{self, Backend, BackendError, BackendTarget},
    config::{Config, DEFAULT_TERMINAL_COMMAND, HerdrConfig, TerminalConfig},
};

pub(crate) use pty::Launch;

/// Output read from the terminal at a time (one binary frame at most).
const READ_BYTES: usize = 16 * 1024;
/// How long an attached process may take to exit once its terminal is closed.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// Whether the app may attach to terminals, and with what command.
#[derive(Debug)]
pub struct TerminalPolicy {
    enabled: bool,
    command: Vec<String>,
    env: Vec<(String, OsString)>,
    open: Arc<Semaphore>,
}

impl Default for TerminalPolicy {
    fn default() -> Self {
        Self::for_herdr(&TerminalConfig::default(), &HerdrConfig::default())
    }
}

impl TerminalPolicy {
    /// The command from `[terminal]`, else the backend's own attach command.
    pub fn from_config(config: &Config, backend: &BackendTarget) -> Self {
        match backend {
            BackendTarget::Herdr(_) => Self::for_herdr(&config.terminal, &config.herdr),
            BackendTarget::HerdrCore(_) => Self::for_core(config),
        }
    }

    /// `hc attach`, pointed at the core named in `[herdr_core]`.
    fn for_core(config: &Config) -> Self {
        let command = match &config.terminal.command {
            Some(command) => command.clone(),
            None => {
                let program = backend::hc_program(config.herdr_core.program.as_deref())
                    .map_or_else(|| "hc".to_owned(), |p| p.to_string_lossy().into_owned());
                vec![program, "attach".into(), "{terminal_id}".into()]
            }
        };
        let mut env = Vec::new();
        if let Some(path) = &config.herdr_core.socket {
            env.push((hc::socket::ENV_SOCKET.into(), path.clone().into()));
        }
        Self {
            enabled: config.terminal.enabled,
            command,
            env,
            open: Arc::new(Semaphore::new(config.terminal.max_open)),
        }
    }

    /// The command from `[terminal]`, pointed at the herdr server named in `[herdr]`.
    pub fn for_herdr(config: &TerminalConfig, herdr: &HerdrConfig) -> Self {
        let command = match &config.command {
            Some(command) => command.clone(),
            None => {
                let mut command: Vec<String> = DEFAULT_TERMINAL_COMMAND.map(String::from).into();
                if config.takeover {
                    command.insert(3, "--takeover".into());
                }
                command
            }
        };
        // The attached client finds the server the same way the bridge did.
        let mut env = Vec::new();
        if let Some(path) = &herdr.socket {
            env.push((socket::ENV_SOCKET_PATH.into(), path.clone().into()));
        } else if let Some(session) = &herdr.session {
            env.push((socket::ENV_SESSION.into(), session.into()));
        }
        Self {
            enabled: config.enabled,
            command,
            env,
            open: Arc::new(Semaphore::new(config.max_open)),
        }
    }

    /// Terminals off.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    /// Runs `argv` (with `{terminal_id}` replaced) instead of herdr, for tests.
    pub fn with_command(argv: &[&str], max_open: usize) -> Self {
        Self {
            enabled: true,
            command: argv.iter().map(|s| (*s).to_owned()).collect(),
            env: Vec::new(),
            open: Arc::new(Semaphore::new(max_open)),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    fn launch(&self, terminal_id: &str) -> Launch {
        let mut env = self.env.clone();
        // What libghostty-vt in the app understands; `xterm-ghostty` is rarely installed.
        env.push(("TERM".into(), "xterm-256color".into()));
        env.push(("COLORTERM".into(), "truecolor".into()));
        Launch {
            argv: self
                .command
                .iter()
                .map(|arg| arg.replace("{terminal_id}", terminal_id))
                .collect(),
            env,
        }
    }
}

/// Why a terminal could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("the bridge does not allow terminals")]
    Disabled,
    #[error("terminal size must be {cols_min}–{cols_max} columns and {rows_min}–{rows_max} rows",
        cols_min = TERMINAL_COLS.start(), cols_max = TERMINAL_COLS.end(),
        rows_min = TERMINAL_ROWS.start(), rows_max = TERMINAL_ROWS.end())]
    BadSize,
    #[error("too many terminals are open on this host; close one first")]
    TooMany,
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error("cannot start {program:?}: {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
}

/// A terminal started for one pane, waiting for its WebSocket.
#[derive(Debug)]
pub(crate) struct Opened {
    pty: pty::Pty,
    child: Child,
    pane_id: String,
    _permit: OwnedSemaphorePermit,
}

pub(crate) fn valid_size(cols: u16, rows: u16) -> bool {
    TERMINAL_COLS.contains(&cols) && TERMINAL_ROWS.contains(&rows)
}

/// Starts the attach command for `pane_id`'s terminal. Done before the WebSocket upgrade, so
/// every failure is an ordinary HTTP error.
pub(crate) async fn open(
    herdr: &Backend,
    policy: &TerminalPolicy,
    pane_id: &str,
    cols: u16,
    rows: u16,
) -> Result<Opened, TerminalError> {
    if !policy.enabled {
        return Err(TerminalError::Disabled);
    }
    if !valid_size(cols, rows) {
        return Err(TerminalError::BadSize);
    }
    let permit = match policy.open.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(TryAcquireError::NoPermits | TryAcquireError::Closed) => {
            return Err(TerminalError::TooMany);
        }
    };
    let terminal_id = match herdr {
        Backend::Herdr(herdr) => {
            herdr
                .pane_get(pane_id)
                .await
                .map_err(BackendError::from)?
                .terminal_id
        }
        Backend::Core(core) => {
            let terminal = core.get(pane_id).await.map_err(BackendError::from)?;
            if !terminal.is_live() {
                return Err(
                    BackendError::Unsupported("the agent's terminal has finished".into()).into(),
                );
            }
            terminal.address
        }
    };
    let launch = policy.launch(&terminal_id);
    let (pty, child) = pty::spawn(&launch, cols, rows).map_err(|source| TerminalError::Spawn {
        program: launch.argv.first().cloned().unwrap_or_default(),
        source,
    })?;
    tracing::info!(pane = %pane_id, terminal = %terminal_id, cols, rows, "terminal opened");
    Ok(Opened {
        pty,
        child,
        pane_id: pane_id.to_owned(),
        _permit: permit,
    })
}

/// Carries bytes between the WebSocket and the terminal until either side ends or the bridge
/// shuts down; then ends the attached process.
pub(crate) async fn serve(socket: WebSocket, opened: Opened, shutdown: CancellationToken) {
    let Opened {
        pty,
        mut child,
        pane_id,
        _permit,
    } = opened;
    let (mut sink, mut stream) = socket.split();

    // Terminal → app. Ends when the attached process closes the terminal.
    let output = async {
        let mut buf = vec![0u8; READ_BYTES];
        loop {
            match pty.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let frame = Message::Binary(bytes::Bytes::copy_from_slice(&buf[..n]));
                    if sink.send(frame).await.is_err() {
                        return Ending::AppGone;
                    }
                }
                Err(error) => {
                    tracing::warn!(pane = %pane_id, %error, "terminal read failed");
                    break;
                }
            }
        }
        Ending::Exited
    };

    // App → terminal. Ends when the app closes the socket.
    let input = async {
        while let Some(message) = stream.next().await {
            match message {
                Ok(Message::Binary(data)) => {
                    if let Err(error) = pty.write_all(&data).await {
                        tracing::debug!(pane = %pane_id, %error, "terminal write failed");
                        break;
                    }
                }
                Ok(Message::Text(text)) => match serde_json::from_str(text.as_str()) {
                    Ok(TerminalControl::Resize { cols, rows }) if valid_size(cols, rows) => {
                        if let Err(error) = pty.resize(cols, rows) {
                            tracing::debug!(pane = %pane_id, %error, "terminal resize failed");
                        }
                    }
                    Ok(other) => tracing::debug!(pane = %pane_id, ?other, "ignored control"),
                    Err(error) => tracing::debug!(pane = %pane_id, %error, "bad control message"),
                },
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(Message::Ping(_) | Message::Pong(_)) => {}
            }
        }
    };

    let ending = tokio::select! {
        ending = output => ending,
        () = input => Ending::AppGone,
        () = shutdown.cancelled() => Ending::Shutdown,
    };

    // Closing the terminal hangs up the attached process; it gets a moment to exit on its own.
    drop(pty);
    let status = finish(&mut child).await;
    tracing::info!(pane = %pane_id, ?ending, ?status, "terminal closed");
    if ending == Ending::AppGone {
        return;
    }
    let mut sink = match stream.reunite(sink) {
        Ok(socket) => socket,
        Err(_) => return,
    };
    let (code, reason) = match ending {
        Ending::Shutdown => (close_code::AWAY, "the bridge is shutting down"),
        _ => (close_code::NORMAL, "the terminal ended"),
    };
    if ending == Ending::Exited {
        let exit = TerminalControl::Exit {
            code: status.and_then(|s| s.code()),
        };
        let text = serde_json::to_string(&exit).expect("control serializes");
        let _ = sink.send(Message::Text(text.into())).await;
    }
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The attached process closed the terminal.
    Exited,
    /// The app closed the socket, or it broke.
    AppGone,
    Shutdown,
}

/// Waits briefly for the attached process, then kills it.
async fn finish(child: &mut Child) -> Option<ExitStatus> {
    if let Ok(Ok(status)) = tokio::time::timeout(EXIT_GRACE, child.wait()).await {
        return Some(status);
    }
    let _ = child.start_kill();
    child.wait().await.ok()
}
