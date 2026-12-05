//! Bridge configuration (`config.toml` in the platform config directory).

use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use kelpie_herdr::launch::AGENT_KINDS;
use rand::RngExt;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Stable random id of this bridge.
    pub host_id: String,
    /// Human-readable machine name shown in the app.
    pub host_label: String,
    #[serde(default)]
    pub herdr: HerdrConfig,
    #[serde(default)]
    pub api: ApiConfig,
    /// Starting agents from the app.
    #[serde(default)]
    pub sessions: SessionsConfig,
    /// Files sent from the app.
    #[serde(default)]
    pub uploads: UploadsConfig,
    /// Agents' conversations as structured text.
    #[serde(default)]
    pub transcripts: TranscriptsConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptsConfig {
    /// Whether the app may read the transcripts agents keep of their conversations.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for TranscriptsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadsConfig {
    /// Whether the app may send files (saved in a private temporary directory).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Largest file accepted, in MiB.
    #[serde(default = "default_upload_mb")]
    pub max_mb: u64,
}

impl Default for UploadsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_mb: default_upload_mb(),
        }
    }
}

fn default_upload_mb() -> u64 {
    25
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsConfig {
    /// Whether the app may start agents in new herdr workspaces or tabs.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Agents the app may start. Default: every agent herdr can start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
}

impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            agents: None,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HerdrConfig {
    /// Explicit herdr API socket. Default: herdr's own lookup (env, then default session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
    /// herdr session name. Ignored if `socket` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiConfig {
    /// Unix socket path. Default: see [`default_socket_path`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
    /// Events kept for clients resuming with `Last-Event-ID`.
    #[serde(default = "default_event_buffer")]
    pub event_buffer: usize,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            socket: None,
            event_buffer: default_event_buffer(),
        }
    }
}

fn default_event_buffer() -> usize {
    1024
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// No config file yet.
    #[error("no configuration at {0}; run `kelpie-bridge init` first")]
    Missing(PathBuf),
    /// `init` would overwrite an existing file.
    #[error("configuration already exists at {0} (use --force to replace it)")]
    Exists(PathBuf),
    /// Could not determine a directory.
    #[error("cannot determine the {0} directory")]
    NoDir(&'static str),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: {message}")]
    Invalid { path: PathBuf, message: String },
    /// Invalid TOML or values.
    #[error("{path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

/// `~/.config/kelpie` on Linux (XDG), `~/Library/Application Support/kelpie` on macOS.
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    Ok(dirs::config_dir()
        .ok_or(ConfigError::NoDir("config"))?
        .join("kelpie"))
}

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join("config.toml"))
}

/// Default API socket: `$XDG_RUNTIME_DIR/kelpie/bridge.sock` on Linux; on macOS (no runtime dir)
/// `~/.kelpie/bridge.sock`, short enough for the 104-byte `sun_path` limit.
pub fn default_socket_path() -> Result<PathBuf, ConfigError> {
    if let Some(runtime) = dirs::runtime_dir() {
        return Ok(runtime.join("kelpie").join("bridge.sock"));
    }
    Ok(dirs::home_dir()
        .ok_or(ConfigError::NoDir("home"))?
        .join(".kelpie")
        .join("bridge.sock"))
}

impl Config {
    pub fn generate(host_label: String) -> Self {
        let id: [u8; 16] = rand::rng().random();
        let host_id = id.iter().map(|b| format!("{b:02x}")).collect();
        Self {
            host_id,
            host_label,
            herdr: HerdrConfig::default(),
            api: ApiConfig::default(),
            sessions: SessionsConfig::default(),
            uploads: UploadsConfig::default(),
            transcripts: TranscriptsConfig::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ConfigError::Missing(path.to_owned()));
            }
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        let config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })?;
        let agents = config.sessions.agents.iter().flatten();
        if let Some(bad) = agents
            .into_iter()
            .find(|a| !AGENT_KINDS.contains(&a.as_str()))
        {
            return Err(ConfigError::Invalid {
                path: path.to_owned(),
                message: format!(
                    "[sessions] agents: herdr cannot start {bad:?} (supported: {})",
                    AGENT_KINDS.join(", ")
                ),
            });
        }
        Ok(config)
    }

    pub fn write(&self, path: &Path, force: bool) -> Result<(), ConfigError> {
        let io = |source| ConfigError::Io {
            path: path.to_owned(),
            source,
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).mode(0o600);
        if force {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let mut file = options.open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => ConfigError::Exists(path.to_owned()),
            _ => io(e),
        })?;
        file.write_all(self.to_toml().as_bytes()).map_err(io)
    }

    /// Renders the configuration as a commented TOML template (unset options appear commented out).
    pub fn to_toml(&self) -> String {
        let quote = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let path = |p: &Option<PathBuf>| p.as_ref().map(|p| quote(&p.to_string_lossy()));
        let line = |key: &str, value: Option<String>, example: &str| match value {
            Some(v) => format!("{key} = {v}\n"),
            None => format!("# {key} = {example}\n"),
        };
        let mut out = String::from("# kelpie-bridge configuration\n\n");
        out += &format!("host_id = {}\n", quote(&self.host_id));
        out += &format!("host_label = {}\n", quote(&self.host_label));
        out += "\n[herdr]\n# Default: herdr's own lookup (HERDR_SOCKET_PATH, HERDR_SESSION, default session).\n";
        out += &line(
            "socket",
            path(&self.herdr.socket),
            "\"/path/to/herdr.sock\"",
        );
        out += &line(
            "session",
            self.herdr.session.as_deref().map(quote),
            "\"work\"",
        );
        out += "\n[api]\n# Default: $XDG_RUNTIME_DIR/kelpie/bridge.sock (Linux), ~/.kelpie/bridge.sock (macOS).\n";
        out += &line("socket", path(&self.api.socket), "\"/path/to/bridge.sock\"");
        out += &format!("event_buffer = {}\n", self.api.event_buffer);
        out += "\n[sessions]\n# Lets the app start agents in new herdr workspaces or tabs.\n";
        out += &format!("enabled = {}\n", self.sessions.enabled);
        out += "# Default: every agent herdr can start.\n";
        out += &line(
            "agents",
            self.sessions.agents.as_ref().map(|a| {
                toml::Value::Array(a.iter().map(|s| toml::Value::String(s.clone())).collect())
                    .to_string()
            }),
            "[\"claude\", \"codex\"]",
        );
        out += "\n[uploads]\n# Lets the app send files, saved in a private temporary directory.\n";
        out += &format!("enabled = {}\n", self.uploads.enabled);
        out += &format!("max_mb = {}\n", self.uploads.max_mb);
        out += "\n[transcripts]\n# Lets the app show conversations as text, read from the agents' own transcript files.\n";
        out += &format!("enabled = {}\n", self.transcripts.enabled);
        out
    }

    pub fn socket_path(&self) -> Result<PathBuf, ConfigError> {
        match &self.api.socket {
            Some(path) => Ok(path.clone()),
            None => default_socket_path(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_load_round_trips_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kelpie").join("config.toml");
        let config = Config::generate("laptop".into());
        assert_eq!(config.host_id.len(), 32);
        config.write(&path, false).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# socket = "),
            "unset options are commented: {text}"
        );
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
        assert!(matches!(
            config.write(&path, false),
            Err(ConfigError::Exists(_))
        ));
        config.write(&path, true).unwrap();
    }

    #[test]
    fn template_round_trips_set_options() {
        let mut config = Config::generate("box \"quoted\"".into());
        config.herdr.session = Some("work".into());
        config.api.socket = Some("/run/k.sock".into());
        config.sessions.agents = Some(vec!["claude".into(), "codex".into()]);
        let parsed: Config = toml::from_str(&config.to_toml()).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn rejects_unknown_keys_and_reports_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(matches!(Config::load(&path), Err(ConfigError::Missing(_))));
        fs::write(&path, "host_id = \"a\"\nhost_label = \"b\"\ntypo = 1\n").unwrap();
        assert!(matches!(
            Config::load(&path),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn rejects_agents_herdr_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let base = "host_id = \"a\"\nhost_label = \"b\"\n[sessions]\n";
        fs::write(&path, format!("{base}agents = [\"claude\", \"bash\"]\n")).unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(err.to_string().contains("\"bash\""), "{err}");
        fs::write(&path, format!("{base}enabled = false\n")).unwrap();
        assert!(!Config::load(&path).unwrap().sessions.enabled);
    }
}
