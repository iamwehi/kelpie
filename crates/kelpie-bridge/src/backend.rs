//! Where agents come from: herdr, or herdr-core (`hc`, behind the Herdr desktop app).
//!
//! The two are separate programs with separate APIs. [`Backend`] holds a client for one of them;
//! the operations every module needs (reading a screen, typing) are here, and modules with more
//! to do (sessions, transcripts, the live terminal, sync) match on it themselves.

use std::path::{Path, PathBuf};

use kelpie_herdr::{CallError, hc, socket::SocketLookup};
use kelpie_proto::{PaneOutput, SERVER_HERDR, SERVER_HERDR_CORE};

use crate::config::{BackendKind, Config};

/// The backend to connect to, and its socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendTarget {
    Herdr(PathBuf),
    HerdrCore(PathBuf),
}

impl BackendTarget {
    /// The program's name as the app shows it: `herdr` or `herdr-core`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Herdr(_) => SERVER_HERDR,
            Self::HerdrCore(_) => SERVER_HERDR_CORE,
        }
    }

    pub fn socket(&self) -> &Path {
        match self {
            Self::Herdr(path) | Self::HerdrCore(path) => path,
        }
    }

    /// The backend `config` names. `auto` picks herdr when `[herdr]` is configured, else
    /// herdr-core when it is installed (its socket or program exists), else herdr. `None` if a
    /// socket cannot be located (no home directory).
    pub fn from_config(config: &Config) -> Option<Self> {
        let herdr = || {
            let lookup = SocketLookup {
                path: config.herdr.socket.as_deref(),
                session: config.herdr.session.as_deref(),
            };
            kelpie_herdr::socket::resolve(&lookup).map(Self::Herdr)
        };
        let core = || hc::socket::resolve(config.herdr_core.socket.as_deref());
        match config.backend {
            BackendKind::Herdr => herdr(),
            BackendKind::HerdrCore => core().map(Self::HerdrCore),
            BackendKind::Auto => {
                let herdr_configured =
                    config.herdr.socket.is_some() || config.herdr.session.is_some();
                if herdr_configured {
                    return herdr();
                }
                match core() {
                    Some(socket)
                        if socket.exists()
                            || hc_program(config.herdr_core.program.as_deref()).is_some() =>
                    {
                        Some(Self::HerdrCore(socket))
                    }
                    _ => herdr(),
                }
            }
        }
    }
}

/// The `hc` program: `explicit`, else `herdr-core` or `hc` on `PATH`, else in `~/.local/bin`
/// (where herdr-core installs itself, and which a service's `PATH` often lacks).
pub fn hc_program(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_owned());
    }
    let names = ["herdr-core", "hc"];
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|path| {
        std::env::split_paths(&path)
            .flat_map(|dir| names.map(|name| dir.join(name)))
            .collect::<Vec<_>>()
    });
    let local = dirs::home_dir()
        .into_iter()
        .flat_map(|home| names.map(|name| home.join(".local").join("bin").join(name)));
    on_path.chain(local).find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// A client for the configured backend.
#[derive(Debug, Clone)]
pub(crate) enum Backend {
    Herdr(kelpie_herdr::Client),
    Core(hc::Client),
}

/// A backend call failed.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error(transparent)]
    Herdr(#[from] CallError),
    #[error(transparent)]
    Core(#[from] hc::CallError),
    /// The request cannot be done with this backend.
    #[error("{0}")]
    Unsupported(String),
}

impl Backend {
    pub(crate) fn new(target: &BackendTarget) -> Self {
        match target {
            BackendTarget::Herdr(socket) => Self::Herdr(kelpie_herdr::Client::new(socket)),
            BackendTarget::HerdrCore(socket) => Self::Core(hc::Client::new(socket)),
        }
    }

    /// The visible screen, or `lines` of history.
    pub(crate) async fn read(
        &self,
        pane_id: &str,
        lines: Option<u32>,
    ) -> Result<PaneOutput, BackendError> {
        Ok(match self {
            Self::Herdr(herdr) => {
                let read = herdr.pane_read(pane_id, lines).await?;
                PaneOutput {
                    pane_id: read.pane_id,
                    text: read.text,
                    truncated: read.truncated,
                }
            }
            Self::Core(core) => {
                let read = core.read(pane_id, lines).await?;
                PaneOutput {
                    pane_id: pane_id.to_owned(),
                    text: read.text,
                    truncated: !read.complete,
                }
            }
        })
    }

    /// Types `text`, then presses `keys`.
    ///
    /// herdr-core pastes text only as a message submitted with Enter (`terminal.send`), so there
    /// text must be followed by `enter`; the app always sends a reply that way. The person on
    /// the phone decided to type, so a blocked agent gets it too.
    pub(crate) async fn send_input(
        &self,
        pane_id: &str,
        text: Option<String>,
        keys: Vec<String>,
    ) -> Result<(), BackendError> {
        match self {
            Self::Herdr(herdr) => Ok(herdr.pane_send_input(pane_id, text, keys).await?),
            Self::Core(core) => {
                let mut keys = keys
                    .iter()
                    .map(|k| core_key(k))
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(text) = text {
                    if keys.first().map(String::as_str) != Some("enter") {
                        return Err(BackendError::Unsupported(
                            "herdr-core only types text followed by Enter".into(),
                        ));
                    }
                    keys.remove(0);
                    core.send(pane_id, &text, true).await?;
                }
                if !keys.is_empty() {
                    core.keys(pane_id, &keys).await?;
                }
                Ok(())
            }
        }
    }
}

/// Kelpie's key name (see [`kelpie_proto::keys`]) as herdr-core names it.
///
/// herdr-core takes `enter`, `esc`, `backspace`, arrows, `f1`–`f12`, single unshifted
/// characters, and `ctrl`/`alt`/`shift`/`meta` combinations; shifted symbols are `shift+` their
/// key on a US layout. It has no `cmd`, `super` or `hyper`.
fn core_key(key: &str) -> Result<String, BackendError> {
    let key = key.trim();
    let key = match key {
        "C-c" | "c-c" => "ctrl+c",
        "+" => "plus",
        other => other,
    };
    let (modifiers, base) = match key.strip_suffix("++") {
        Some(modifiers) => (modifiers, "plus"),
        None => match key.rsplit_once('+') {
            Some((modifiers, base)) => (modifiers, base),
            None => ("", key),
        },
    };
    let mut out: Vec<String> = Vec::new();
    for modifier in modifiers.split('+').filter(|m| !m.trim().is_empty()) {
        let modifier = match modifier.trim().to_lowercase().as_str() {
            "ctrl" | "control" => "ctrl",
            "alt" | "option" => "alt",
            "shift" => "shift",
            "meta" => "meta",
            _ => {
                return Err(BackendError::Unsupported(format!(
                    "herdr-core cannot press {key:?} (no {modifier} key)"
                )));
            }
        };
        out.push(modifier.to_owned());
    }
    let lower = base.to_lowercase();
    let base = match lower.as_str() {
        "return" => "enter",
        "escape" => "esc",
        "bs" => "backspace",
        "minus" => "-",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "quote" => "'",
        "semicolon" => ";",
        "backtick" => "`",
        "double_quote" | "double-quote" | "\"" => "shift+'",
        "colon" | ":" => "shift+;",
        "percent" | "%" => "shift+5",
        "ampersand" | "&" => "shift+7",
        "plus" => "shift+=",
        _ => base,
    };
    out.push(base.to_owned());
    Ok(out.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_take_herdr_core_names() {
        for (kelpie, core) in [
            ("enter", "enter"),
            ("Return", "enter"),
            ("escape", "esc"),
            ("bs", "backspace"),
            ("C-c", "ctrl+c"),
            ("control+c", "ctrl+c"),
            ("option+x", "alt+x"),
            ("y", "y"),
            ("up", "up"),
            ("minus", "-"),
            ("colon", "shift+;"),
            ("+", "shift+="),
            ("ctrl++", "ctrl+shift+="),
            ("f5", "f5"),
        ] {
            assert_eq!(core_key(kelpie).unwrap(), core, "{kelpie}");
        }
        assert!(core_key("cmd+k").is_err());
    }

    #[test]
    fn auto_prefers_configured_herdr_then_installed_core() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::generate("box".into());
        config.herdr_core.socket = Some(dir.path().join("missing.sock"));
        config.herdr_core.program = None;
        config.herdr.socket = Some(dir.path().join("herdr.sock"));
        assert_eq!(
            BackendTarget::from_config(&config),
            Some(BackendTarget::Herdr(dir.path().join("herdr.sock")))
        );
        config.herdr.socket = None;
        let core = dir.path().join("core.sock");
        std::fs::write(&core, "").unwrap();
        config.herdr_core.socket = Some(core.clone());
        assert_eq!(
            BackendTarget::from_config(&config),
            Some(BackendTarget::HerdrCore(core.clone()))
        );
        config.backend = BackendKind::Herdr;
        assert!(matches!(
            BackendTarget::from_config(&config),
            Some(BackendTarget::Herdr(_))
        ));
        config.backend = BackendKind::HerdrCore;
        config.herdr_core.socket = Some(dir.path().join("elsewhere.sock"));
        assert_eq!(
            BackendTarget::from_config(&config),
            Some(BackendTarget::HerdrCore(dir.path().join("elsewhere.sock")))
        );
    }
}
