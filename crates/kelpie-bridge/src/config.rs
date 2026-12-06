//! Bridge configuration (`config.toml` in the platform config directory).

use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use kelpie_herdr::launch::AGENT_KINDS;
use kelpie_proto::AgentStatus;
use rand::RngExt;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Stable random id of this bridge.
    pub host_id: String,
    /// Human-readable machine name shown in the app.
    pub host_label: String,
    /// Where agents come from: herdr, or herdr-core (the Herdr desktop app).
    #[serde(default)]
    pub backend: BackendKind,
    #[serde(default)]
    pub herdr: HerdrConfig,
    #[serde(default)]
    pub herdr_core: HerdrCoreConfig,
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
    /// Notifications sent to the app through UnifiedPush (Web Push).
    #[serde(default)]
    pub push: PushConfig,
    /// The app's live terminal (`herdr terminal attach` in a pseudo-terminal).
    #[serde(default)]
    pub terminal: TerminalConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalConfig {
    /// Whether the app may attach to a pane's terminal.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Program and arguments that attach to one terminal; `{terminal_id}` is replaced in each.
    /// Default: [`DEFAULT_TERMINAL_COMMAND`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Pass `--takeover` to the default command, taking the terminal from another attached client.
    #[serde(default)]
    pub takeover: bool,
    /// Terminals open at once, over all devices.
    #[serde(default = "default_terminal_max_open")]
    pub max_open: usize,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: None,
            takeover: false,
            max_open: default_terminal_max_open(),
        }
    }
}

/// `herdr terminal attach` for the pane's terminal (`docs/VERIFY.md` §1.7).
pub const DEFAULT_TERMINAL_COMMAND: [&str; 4] = ["herdr", "terminal", "attach", "{terminal_id}"];

fn default_terminal_max_open() -> usize {
    4
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushConfig {
    /// Whether the app may register for notifications.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Statuses that notify: any of `blocked`, `error`, `done`.
    #[serde(default = "default_push_notify")]
    pub notify: Vec<AgentStatus>,
    /// Seconds a status must last before it is notified (agents flicker between states).
    #[serde(default = "default_push_debounce")]
    pub debounce_secs: u64,
    /// Include the last lines of a blocked agent's screen (encrypted for the phone).
    #[serde(default = "default_true")]
    pub excerpt: bool,
    /// Accept `http://` endpoints, e.g. a push server on the local network.
    #[serde(default)]
    pub allow_http: bool,
    /// Contact for push services (VAPID `sub`), e.g. `mailto:you@example.org`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            notify: default_push_notify(),
            debounce_secs: default_push_debounce(),
            excerpt: true,
            allow_http: false,
            contact: None,
        }
    }
}

/// Statuses `[push] notify` may name.
pub const PUSH_STATUSES: [AgentStatus; 3] =
    [AgentStatus::Blocked, AgentStatus::Error, AgentStatus::Done];

fn default_push_notify() -> Vec<AgentStatus> {
    PUSH_STATUSES.to_vec()
}

fn default_push_debounce() -> u64 {
    5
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
    /// Agents the app may start (`shell`: a plain shell). Default: every agent herdr can start,
    /// and a plain shell. Either way the app is offered only the agents installed.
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

/// Which program the bridge gets agents from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    /// herdr-core when it is installed (its socket or `hc` exists), else herdr.
    #[default]
    Auto,
    /// herdr, the terminal multiplexer.
    Herdr,
    /// herdr-core (`hc`), behind the Herdr desktop app.
    HerdrCore,
}

impl BackendKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Herdr => "herdr",
            Self::HerdrCore => "herdr-core",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HerdrCoreConfig {
    /// Explicit herdr-core socket. Default: `HC_TERMINAL_SOCKET`, else the default core's
    /// (`~/.local/state/herdr-core/default/default.sock`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
    /// The `hc` program, for the live terminal (`hc attach`). Default: `hc` or `herdr-core` on
    /// `PATH`, else `~/.local/bin/hc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<PathBuf>,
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
            backend: BackendKind::default(),
            herdr: HerdrConfig::default(),
            herdr_core: HerdrCoreConfig::default(),
            api: ApiConfig::default(),
            sessions: SessionsConfig::default(),
            uploads: UploadsConfig::default(),
            transcripts: TranscriptsConfig::default(),
            push: PushConfig::default(),
            terminal: TerminalConfig::default(),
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
        let invalid = |message: String| ConfigError::Invalid {
            path: path.to_owned(),
            message,
        };
        if let Some(bad) = config
            .push
            .notify
            .iter()
            .find(|s| !PUSH_STATUSES.contains(s))
        {
            return Err(invalid(format!(
                "[push] notify: {:?} cannot be notified (use blocked, error and done)",
                status_name(*bad)
            )));
        }
        if let Some(contact) = &config.push.contact
            && !(contact.starts_with("mailto:") || contact.starts_with("https://"))
        {
            return Err(invalid(format!(
                "[push] contact: {contact:?} must start with mailto: or https://"
            )));
        }
        if let Some(command) = &config.terminal.command
            && !command.iter().any(|arg| arg.contains("{terminal_id}"))
        {
            return Err(invalid(
                "[terminal] command: must contain {terminal_id}, e.g. [\"herdr\", \"terminal\", \"attach\", \"{terminal_id}\"]"
                    .into(),
            ));
        }
        if config.terminal.max_open == 0 {
            return Err(invalid(
                "[terminal] max_open: must be at least 1 (use enabled = false to turn terminals off)"
                    .into(),
            ));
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
        out += "# Where agents come from: \"herdr\", \"herdr-core\" (the Herdr desktop app), or \"auto\":\n# herdr-core when it is installed, else herdr.\n";
        out += &format!("backend = {}\n", quote(self.backend.name()));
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
        out += "\n[herdr_core]\n# Default: HC_TERMINAL_SOCKET, else ~/.local/state/herdr-core/default/default.sock.\n";
        out += &line(
            "socket",
            path(&self.herdr_core.socket),
            "\"/path/to/default.sock\"",
        );
        out +=
            "# The hc program, for the live terminal. Default: hc on PATH, else ~/.local/bin/hc.\n";
        out += &line("program", path(&self.herdr_core.program), "\"/path/to/hc\"");
        out += "\n[api]\n# Default: $XDG_RUNTIME_DIR/kelpie/bridge.sock (Linux), ~/.kelpie/bridge.sock (macOS).\n";
        out += &line("socket", path(&self.api.socket), "\"/path/to/bridge.sock\"");
        out += &format!("event_buffer = {}\n", self.api.event_buffer);
        out += "\n[sessions]\n# Lets the app start agents in new workspaces or tabs (spaces and tabs in the desktop app).\n";
        out += &format!("enabled = {}\n", self.sessions.enabled);
        out += "# Default: every agent the backend can start.\n";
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
        out += "\n[push]\n# Lets the app register for notifications (UnifiedPush). Messages are encrypted for the phone.\n";
        out += &format!("enabled = {}\n", self.push.enabled);
        out += "# Statuses that notify: blocked, error, done.\n";
        out += &format!(
            "notify = {}\n",
            toml::Value::Array(
                self.push
                    .notify
                    .iter()
                    .map(|s| toml::Value::String(status_name(*s)))
                    .collect()
            )
        );
        out += "# Seconds a status must last before it is notified.\n";
        out += &format!("debounce_secs = {}\n", self.push.debounce_secs);
        out += "# Include the last lines of a blocked agent's screen.\n";
        out += &format!("excerpt = {}\n", self.push.excerpt);
        out += "# Accept http:// push endpoints (e.g. a ntfy server on the local network).\n";
        out += &format!("allow_http = {}\n", self.push.allow_http);
        out += "# Contact for push services (VAPID \"sub\").\n";
        out += &line(
            "contact",
            self.push.contact.as_deref().map(quote),
            "\"mailto:you@example.org\"",
        );
        out += "\n[terminal]\n# Lets the app show a pane's live terminal and type into it.\n";
        out += &format!("enabled = {}\n", self.terminal.enabled);
        out += "# Attaches to one terminal; {terminal_id} is replaced. Default: herdr terminal attach, or hc attach.\n";
        out += &line(
            "command",
            self.terminal.command.as_ref().map(|c| {
                toml::Value::Array(c.iter().map(|s| toml::Value::String(s.clone())).collect())
                    .to_string()
            }),
            "[\"herdr\", \"terminal\", \"attach\", \"{terminal_id}\"]",
        );
        out += "# Take the terminal from another attached client (default command only).\n";
        out += &format!("takeover = {}\n", self.terminal.takeover);
        out += "# Terminals open at once, over all devices.\n";
        out += &format!("max_open = {}\n", self.terminal.max_open);
        out
    }

    /// Where the bridge keeps its push key and the devices' push subscriptions: next to the
    /// configuration file.
    pub fn push_state_path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("push.json")
    }

    /// Where the bridge keeps the shells it started on herdr: next to the configuration file.
    pub fn shells_path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("shells.json")
    }

    /// Where `kelpie-bridge devices revoke` records revoked devices: next to the configuration
    /// file.
    pub fn revoked_path(config_path: &Path) -> PathBuf {
        config_path.with_file_name("revoked.json")
    }

    pub fn socket_path(&self) -> Result<PathBuf, ConfigError> {
        match &self.api.socket {
            Some(path) => Ok(path.clone()),
            None => default_socket_path(),
        }
    }
}

fn status_name(status: AgentStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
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
        config.push.notify = vec![AgentStatus::Blocked];
        config.push.contact = Some("mailto:me@example.org".into());
        config.push.allow_http = true;
        config.terminal.command = Some(vec![
            "herdr".into(),
            "attach".into(),
            "{terminal_id}".into(),
        ]);
        config.terminal.takeover = true;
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

#[cfg(test)]
mod push_tests {
    use super::*;

    #[test]
    fn push_defaults_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let base = "host_id = \"a\"\nhost_label = \"b\"\n";
        fs::write(&path, base).unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.push, PushConfig::default());
        assert_eq!(config.push.notify, PUSH_STATUSES.to_vec());
        for (bad, needle) in [
            ("notify = [\"working\"]", "working"),
            ("contact = \"me@example.org\"", "mailto:"),
        ] {
            fs::write(&path, format!("{base}[push]\n{bad}\n")).unwrap();
            let err = Config::load(&path).unwrap_err().to_string();
            assert!(err.contains(needle), "{err}");
        }
        assert_eq!(Config::push_state_path(&path), dir.path().join("push.json"));
    }

    #[test]
    fn terminal_defaults_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let base = "host_id = \"a\"\nhost_label = \"b\"\n";
        fs::write(&path, base).unwrap();
        assert_eq!(
            Config::load(&path).unwrap().terminal,
            TerminalConfig::default()
        );
        for (bad, needle) in [
            ("command = [\"herdr\", \"attach\"]", "{terminal_id}"),
            ("max_open = 0", "max_open"),
        ] {
            fs::write(&path, format!("{base}[terminal]\n{bad}\n")).unwrap();
            let err = Config::load(&path).unwrap_err().to_string();
            assert!(err.contains(needle), "{err}");
        }
    }
}
