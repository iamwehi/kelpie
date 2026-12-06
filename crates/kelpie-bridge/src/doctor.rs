//! `kelpie-bridge doctor`: checks what the app needs on this machine and explains each problem
//! in plain words, with what to do about it.
//!
//! The checks only read: the configuration, herdr's (or herdr-core's) and the bridge's sockets,
//! sshd (a connection that does not log in), `sshd_config` as far as it is readable, and
//! `authorized_keys`.

use std::{
    fmt, fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use kelpie_core::{BridgeClient, ssh, transport::UnixConnector};
use kelpie_herdr::{
    Client, hc,
    version::{self, Compatibility},
};

use crate::{
    backend::BackendTarget,
    config::{Config, ConfigError},
    devices::{self, KEY_OPTIONS},
    push, revocation,
};

/// How long a socket may take to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(3);

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    /// Works, but worth knowing or fixing.
    Warn,
    /// The app cannot work (or is less safe than it should be) until this is fixed.
    Fail,
}

/// One thing the doctor checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    /// What was checked, e.g. `herdr`.
    pub topic: &'static str,
    /// What was found.
    pub detail: String,
    /// What to do about it.
    pub fix: Option<String>,
}

impl Finding {
    fn ok(topic: &'static str, detail: impl Into<String>) -> Self {
        Self {
            level: Level::Ok,
            topic,
            detail: detail.into(),
            fix: None,
        }
    }

    fn warn(topic: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            level: Level::Warn,
            topic,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn fail(topic: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            level: Level::Fail,
            topic,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mark = match self.level {
            Level::Ok => "ok  ",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        };
        write!(f, "{mark}  {:<15} {}", self.topic, self.detail)?;
        if let Some(fix) = &self.fix {
            write!(f, "\n      {:<15} → {fix}", "")?;
        }
        Ok(())
    }
}

/// What to check.
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub config_path: PathBuf,
    pub authorized_keys: PathBuf,
    /// sshd's port; `None`: the first `Port` in `sshd_config`, else 22.
    pub ssh_port: Option<u16>,
    pub sshd_config: PathBuf,
    pub user: String,
    pub home: PathBuf,
}

/// Runs every check.
pub async fn run(options: &DoctorOptions) -> Vec<Finding> {
    let mut findings = Vec::new();
    let sshd = SshdConfig::read(&options.sshd_config);
    match Config::load(&options.config_path) {
        Ok(config) => {
            findings.push(Finding::ok(
                "configuration",
                format!(
                    "{} (host \"{}\")",
                    options.config_path.display(),
                    config.host_label
                ),
            ));
            findings.push(check_backend(&config).await);
            findings.extend(check_bridge(&config).await);
            findings.extend(check_push(&config, &options.config_path));
        }
        Err(ConfigError::Missing(path)) => findings.push(Finding::fail(
            "configuration",
            format!("none at {}", path.display()),
            "create it: kelpie-bridge init (or pass --config)",
        )),
        Err(error) => findings.push(Finding::fail(
            "configuration",
            error.to_string(),
            "fix the file, or move it aside and run kelpie-bridge init",
        )),
    }
    let port = options
        .ssh_port
        .or_else(|| sshd.as_ref().ok().and_then(|c| c.port))
        .unwrap_or(22);
    findings.push(check_sshd(port).await);
    findings.extend(check_sshd_config(&sshd, options));
    findings.extend(check_authorized_keys(options));
    findings.extend(check_revoked(options));
    findings
}

async fn check_backend(config: &Config) -> Finding {
    match BackendTarget::from_config(config) {
        Some(BackendTarget::Herdr(socket)) => check_herdr(&socket).await,
        Some(BackendTarget::HerdrCore(socket)) => check_core(&socket).await,
        None => Finding::fail(
            "herdr",
            "cannot tell where herdr's or herdr-core's socket is (no home directory)",
            "set [herdr] socket or [herdr_core] socket in the configuration",
        ),
    }
}

async fn check_core(socket: &Path) -> Finding {
    let hello = tokio::time::timeout(ANSWER_WITHIN, hc::Client::new(socket).hello()).await;
    match hello {
        Ok(Ok(hello)) if hello.generation == hc::GENERATION => Finding::ok(
            "herdr-core",
            format!("{} on {}", hello.version, socket.display()),
        ),
        Ok(Ok(hello)) => Finding::fail(
            "herdr-core",
            format!(
                "{} speaks protocol generation {}; this bridge speaks {}",
                hello.version,
                hello.generation,
                hc::GENERATION
            ),
            "update kelpie-bridge (or herdr-core)",
        ),
        Ok(Err(error)) => Finding::fail(
            "herdr-core",
            format!("no herdr-core answers on {} ({error})", socket.display()),
            "open the Herdr app, or start the core: hc server start; to use herdr instead, set \
             backend = \"herdr\" in the configuration",
        ),
        Err(_) => Finding::fail(
            "herdr-core",
            format!(
                "herdr-core on {} did not answer within 3 s",
                socket.display()
            ),
            "restart it: hc server restart",
        ),
    }
}

async fn check_herdr(socket: &Path) -> Finding {
    let ping = tokio::time::timeout(ANSWER_WITHIN, Client::new(socket).ping()).await;
    let pong = match ping {
        Ok(Ok(pong)) => pong,
        Ok(Err(error)) => {
            return Finding::fail(
                "herdr",
                format!("no herdr answers on {} ({error})", socket.display()),
                "start herdr (run `herdr`, or `herdr server` to keep it in the background); if it \
                 runs as a named session, set [herdr] session in the configuration",
            );
        }
        Err(_) => {
            return Finding::fail(
                "herdr",
                format!("herdr on {} did not answer within 3 s", socket.display()),
                "restart herdr",
            );
        }
    };
    match version::check(&pong) {
        Ok(Compatibility::Supported) => {
            Finding::ok("herdr", format!("{} on {}", pong.version, socket.display()))
        }
        Ok(Compatibility::ProtocolDiffers { server }) => Finding::warn(
            "herdr",
            format!(
                "{} speaks protocol {server}, which this bridge was not built against",
                pong.version
            ),
            "it probably works; if something misbehaves, update kelpie-bridge",
        ),
        Err(unsupported) => Finding::fail(
            "herdr",
            unsupported.to_string(),
            "install a supported herdr version",
        ),
    }
}

async fn check_bridge(config: &Config) -> Vec<Finding> {
    let socket = match config.socket_path() {
        Ok(socket) => socket,
        Err(error) => {
            return vec![Finding::fail(
                "bridge",
                error.to_string(),
                "set [api] socket in the configuration",
            )];
        }
    };
    let mut findings = Vec::new();
    if let Some(dir) = socket.parent()
        && let Some(problem) = private_problem(dir, 0o077)
    {
        findings.push(Finding::fail(
            "bridge socket",
            format!("{}: {problem}", dir.display()),
            format!(
                "only you may use the bridge's directory: chmod 700 {}",
                dir.display()
            ),
        ));
    }
    if socket.exists()
        && let Some(problem) = private_problem(&socket, 0o077)
    {
        findings.push(Finding::fail(
            "bridge socket",
            format!("{}: {problem}", socket.display()),
            "restart the bridge, which recreates it with the right permissions",
        ));
    }
    let client = BridgeClient::new(Arc::new(UnixConnector::new(socket.clone())), "doctor");
    match tokio::time::timeout(ANSWER_WITHIN, client.info()).await {
        Ok(Ok(info)) => {
            if info.host_id != config.host_id {
                findings.push(Finding::warn(
                    "bridge",
                    format!(
                        "the bridge on {} is \"{}\", started from another configuration",
                        socket.display(),
                        info.host_label
                    ),
                    "stop it and start it again with this configuration",
                ));
            }
            findings.push(if info.herdr.connected {
                Finding::ok(
                    "bridge",
                    format!(
                        "{} running on {} ({})",
                        info.bridge_version,
                        socket.display(),
                        info.capabilities.join(", ")
                    ),
                )
            } else {
                Finding::fail(
                    "bridge",
                    format!(
                        "running on {}, but not connected to {server}",
                        socket.display(),
                        server = info.herdr.server.as_deref().unwrap_or("herdr"),
                    ),
                    "see the line above; the bridge reconnects on its own",
                )
            });
        }
        Ok(Err(error)) => findings.push(Finding::fail(
            "bridge",
            format!("not running ({}: {error})", socket.display()),
            "start it: kelpie-bridge run",
        )),
        Err(_) => findings.push(Finding::fail(
            "bridge",
            format!("{} did not answer within 3 s", socket.display()),
            "restart it: stop kelpie-bridge, then kelpie-bridge run",
        )),
    }
    findings
}

fn check_push(config: &Config, config_path: &Path) -> Vec<Finding> {
    if !config.push.enabled {
        return vec![Finding::ok(
            "notifications",
            "turned off in the configuration",
        )];
    }
    match push::registered_devices(&Config::push_state_path(config_path)) {
        Ok(devices) if devices.is_empty() => vec![Finding::ok(
            "notifications",
            "on; no device has registered yet (Settings › Notifications in the app)",
        )],
        Ok(devices) => vec![Finding::ok(
            "notifications",
            format!("on; {} device(s) registered", devices.len()),
        )],
        Err(error) => vec![Finding::fail(
            "notifications",
            format!("cannot read the push state: {error}"),
            "move push.json aside and restart the bridge (devices then register again)",
        )],
    }
}

async fn check_sshd(port: u16) -> Finding {
    match ssh::probe("127.0.0.1", port).await {
        Ok(probe) if probe.kex == ssh::PQ_KEX => Finding::ok(
            "sshd",
            format!(
                "port {port}, host key {}, post-quantum key exchange",
                probe.host_key
            ),
        ),
        Ok(probe) => Finding::warn(
            "sshd",
            format!(
                "port {port} works, but offers no post-quantum key exchange ({} instead of {})",
                probe.kex,
                ssh::PQ_KEX
            ),
            "connections are encrypted, but recorded traffic could be decrypted by a future \
             quantum computer; OpenSSH 9.9 or later offers it",
        ),
        Err(error) => Finding::fail(
            "sshd",
            format!("cannot reach an SSH server on port {port}: {error}"),
            if cfg!(target_os = "macos") {
                "turn on Remote Login: System Settings › General › Sharing › Remote Login \
                 (or pass --port if sshd listens elsewhere)"
            } else {
                "install and start OpenSSH, e.g. `sudo apt install openssh-server` and `sudo \
                 systemctl enable --now ssh` (or pass --port if sshd listens elsewhere)"
            },
        ),
    }
}

fn check_sshd_config(sshd: &Result<SshdConfig, String>, options: &DoctorOptions) -> Vec<Finding> {
    let config = match sshd {
        Ok(config) => config,
        Err(error) => {
            return vec![Finding::warn(
                "sshd_config",
                format!("not checked: {error}"),
                "if the app cannot connect, check that sshd allows public keys and unix-socket \
                 forwarding (AllowStreamLocalForwarding)",
            )];
        }
    };
    let file = options.sshd_config.display();
    let mut findings = Vec::new();
    let value = |key: &str| config.get(key).map(str::to_ascii_lowercase);
    if let Some(v) = value("allowstreamlocalforwarding")
        && (v == "no" || v == "remote")
    {
        findings.push(Finding::fail(
            "sshd_config",
            format!("AllowStreamLocalForwarding {v}: the app reaches the bridge by forwarding to its socket"),
            format!("set AllowStreamLocalForwarding yes (or local) in {file}, then reload sshd"),
        ));
    }
    if value("disableforwarding").as_deref() == Some("yes") {
        findings.push(Finding::fail(
            "sshd_config",
            "DisableForwarding yes: the app reaches the bridge by forwarding to its socket",
            format!("remove DisableForwarding from {file}, then reload sshd"),
        ));
    }
    if value("pubkeyauthentication").as_deref() == Some("no") {
        findings.push(Finding::fail(
            "sshd_config",
            "PubkeyAuthentication no: the app logs in with a key",
            format!("set PubkeyAuthentication yes in {file}, then reload sshd"),
        ));
    }
    if let Some(files) = config.get("authorizedkeysfile") {
        let listed = files
            .split_whitespace()
            .any(|f| expand_keys_path(f, &options.user, &options.home) == options.authorized_keys);
        if !listed {
            findings.push(Finding::warn(
                "sshd_config",
                format!(
                    "AuthorizedKeysFile is \"{files}\", which does not include {}",
                    options.authorized_keys.display()
                ),
                "pass the file sshd reads as --authorized-keys to pair, devices and doctor",
            ));
        }
    }
    if let Some(allowed) = config.get("allowusers")
        && !allowed
            .split_whitespace()
            .any(|p| wildcard(p.split('@').next().unwrap_or(p), &options.user))
    {
        findings.push(Finding::fail(
            "sshd_config",
            format!("AllowUsers does not include {}", options.user),
            format!(
                "add {} to AllowUsers in {file}, then reload sshd",
                options.user
            ),
        ));
    }
    if let Some(denied) = config.get("denyusers")
        && denied
            .split_whitespace()
            .any(|p| wildcard(p.split('@').next().unwrap_or(p), &options.user))
    {
        findings.push(Finding::fail(
            "sshd_config",
            format!("DenyUsers includes {}", options.user),
            format!(
                "remove {} from DenyUsers in {file}, then reload sshd",
                options.user
            ),
        ));
    }
    if findings.is_empty() {
        let mut detail = format!("{file}: public keys and socket forwarding allowed");
        if config.has_match {
            detail += " (Match blocks not evaluated)";
        }
        findings.push(Finding::ok("sshd_config", detail));
    }
    findings
}

fn check_authorized_keys(options: &DoctorOptions) -> Vec<Finding> {
    let path = &options.authorized_keys;
    let mut findings = Vec::new();
    // sshd (StrictModes, the default) ignores keys that others could have written.
    let mut chain = vec![options.home.clone()];
    if let Some(dir) = path.parent()
        && dir != options.home
    {
        chain.push(dir.to_owned());
    }
    chain.push(path.clone());
    // Missing parts are created by `pair`.
    for item in chain.iter().filter(|p| p.exists()) {
        if let Some(problem) = private_problem(item, 0o002) {
            findings.push(Finding::fail(
                "authorized_keys",
                format!("{}: {problem}, so sshd ignores the keys", item.display()),
                format!("chmod go-w {}", item.display()),
            ));
        } else if let Some(problem) = private_problem(item, 0o020) {
            // Upstream OpenSSH refuses this too; Debian and Ubuntu allow it when the group is
            // the user's own.
            findings.push(Finding::warn(
                "authorized_keys",
                format!("{}: {problem}; sshd may ignore the keys", item.display()),
                format!("chmod g-w {}", item.display()),
            ));
        }
    }
    let paired = match devices::list(path) {
        Ok(paired) => paired,
        Err(error) => {
            findings.push(Finding::fail(
                "authorized_keys",
                error.to_string(),
                "check the file's permissions",
            ));
            return findings;
        }
    };
    let loose = unrestricted_device_keys(path);
    if !loose.is_empty() {
        findings.push(Finding::fail(
            "authorized_keys",
            format!(
                "device key(s) without Kelpie's restrictions, able to open a shell: {}",
                loose.join(", ")
            ),
            format!("start those lines with {KEY_OPTIONS}, or revoke and pair the devices again"),
        ));
    }
    if paired.is_empty() {
        findings.push(Finding::warn(
            "authorized_keys",
            format!("no phone is paired yet ({})", path.display()),
            "pair one: kelpie-bridge pair",
        ));
    } else if findings.is_empty() {
        findings.push(Finding::ok(
            "authorized_keys",
            format!(
                "{} paired device(s), restricted to forwarding ({})",
                paired.len(),
                path.display()
            ),
        ));
    }
    findings
}

fn check_revoked(options: &DoctorOptions) -> Vec<Finding> {
    let file = Config::revoked_path(&options.config_path);
    let revoked = match revocation::load(&file) {
        Ok(revoked) => revoked,
        Err(error) => {
            return vec![Finding::fail(
                "revoked devices",
                error.to_string(),
                "fix or remove the file; until then the bridge keeps refusing the devices it had read",
            )];
        }
    };
    let paired = devices::list(&options.authorized_keys).unwrap_or_default();
    let back: Vec<&str> = revoked
        .values()
        .filter(|r| paired.iter().any(|p| p.fingerprint == r.fingerprint))
        .map(|r| r.name.as_str())
        .collect();
    if !back.is_empty() {
        return vec![Finding::warn(
            "revoked devices",
            format!(
                "back in authorized_keys but still refused by the bridge: {}",
                back.join(", ")
            ),
            "to let one in again: kelpie-bridge devices authorize '<its key>'; otherwise revoke it again",
        )];
    }
    if revoked.is_empty() {
        Vec::new()
    } else {
        vec![Finding::ok(
            "revoked devices",
            format!("{} device(s) refused", revoked.len()),
        )]
    }
}

/// Why `path` is not private to the current user: owned by someone else, or with any of
/// `forbidden` mode bits set.
fn private_problem(path: &Path, forbidden: u32) -> Option<String> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) => return Some(format!("cannot inspect it ({error})")),
    };
    let me = rustix::process::getuid().as_raw();
    if meta.uid() != me && meta.uid() != 0 {
        return Some(format!("owned by user id {}, not you", meta.uid()));
    }
    let mode = meta.permissions().mode() & 0o777;
    (mode & forbidden != 0).then(|| {
        let who = if mode & 0o002 != 0 {
            "anyone"
        } else {
            "your group"
        };
        format!("mode {mode:03o} lets {who} in")
    })
}

/// Names on lines marked as Kelpie devices that lack [`KEY_OPTIONS`].
fn unrestricted_device_keys(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let name = line
                .split_whitespace()
                .last()?
                .strip_prefix(devices::COMMENT_PREFIX)?;
            (!line.trim_start().starts_with(KEY_OPTIONS)).then(|| name.to_owned())
        })
        .collect()
}

/// An `AuthorizedKeysFile` entry as a path: `%h`, `%u` and `%%` expanded, relative to the home.
fn expand_keys_path(entry: &str, user: &str, home: &Path) -> PathBuf {
    let mut out = String::new();
    let mut chars = entry.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(&home.to_string_lossy()),
            Some('u') => out.push_str(user),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    let path = PathBuf::from(out);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// `pattern` (with `*` and `?`) matches all of `text`.
fn wildcard(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|i| go(rest, &t[i..])),
            Some(('?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

/// The global part of `sshd_config` (before any `Match`), with `Include`s followed: for each
/// keyword, the first value, as sshd takes it.
#[derive(Debug, Default)]
struct SshdConfig {
    values: std::collections::HashMap<String, String>,
    port: Option<u16>,
    has_match: bool,
}

impl SshdConfig {
    fn read(path: &Path) -> Result<Self, String> {
        let mut config = Self::default();
        let base = path.parent().unwrap_or(Path::new("/etc/ssh")).to_owned();
        config.read_file(path, &base, 0)?;
        Ok(config)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    fn read_file(&mut self, path: &Path, base: &Path, depth: u32) -> Result<(), String> {
        if depth > 8 {
            return Err(format!("{}: Include nested too deeply", path.display()));
        }
        let text =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        for line in text.lines() {
            if self.has_match {
                return Ok(());
            }
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = match line.find(|c: char| c.is_whitespace() || c == '=') {
                Some(at) => (
                    &line[..at],
                    line[at..].trim_start_matches(|c: char| c.is_whitespace() || c == '='),
                ),
                None => (line, ""),
            };
            let key = key.to_ascii_lowercase();
            match key.as_str() {
                "match" => self.has_match = true,
                "include" => {
                    for pattern in value.split_whitespace() {
                        for file in expand_include(pattern, base) {
                            // A missing or unreadable included file is skipped, as sshd does
                            // for globs that match nothing.
                            let _ = self.read_file(&file, base, depth + 1);
                        }
                    }
                }
                "port" => {
                    if self.port.is_none() {
                        self.port = value.parse().ok();
                    }
                }
                // Lists that accumulate over several lines.
                "allowusers" | "denyusers" => {
                    let entry = self.values.entry(key).or_default();
                    if !entry.is_empty() {
                        entry.push(' ');
                    }
                    entry.push_str(value);
                }
                _ => {
                    self.values.entry(key).or_insert_with(|| value.to_owned());
                }
            }
        }
        Ok(())
    }
}

/// The files an `Include` pattern names (relative to `base`; wildcards in the file name only),
/// in lexical order as sshd reads them.
fn expand_include(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let path = if Path::new(pattern).is_absolute() {
        PathBuf::from(pattern)
    } else {
        base.join(pattern)
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| wildcard(&name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_global_part_of_sshd_config_with_includes() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("sshd_config");
        fs::create_dir(dir.path().join("sshd_config.d")).unwrap();
        fs::write(
            dir.path().join("sshd_config.d/10-first.conf"),
            "AllowStreamLocalForwarding no\nAllowUsers alice\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("sshd_config.d/ignored.txt"),
            "PubkeyAuthentication no\n",
        )
        .unwrap();
        fs::write(
            &main,
            "# comment\nInclude sshd_config.d/*.conf\nPort 2222\nAllowStreamLocalForwarding=yes\n\
             AllowUsers bob@10.0.0.* car?l\nMatch User guest\n  PubkeyAuthentication no\n",
        )
        .unwrap();
        let config = SshdConfig::read(&main).unwrap();
        // The first value wins: the included file's.
        assert_eq!(config.get("allowstreamlocalforwarding"), Some("no"));
        assert_eq!(config.get("allowusers"), Some("alice bob@10.0.0.* car?l"));
        assert_eq!(config.port, Some(2222));
        assert_eq!(config.get("pubkeyauthentication"), None);
        assert!(config.has_match);
        assert!(SshdConfig::read(&dir.path().join("missing")).is_err());
    }

    fn options(dir: &Path) -> DoctorOptions {
        DoctorOptions {
            config_path: dir.join("config.toml"),
            authorized_keys: dir.join(".ssh/authorized_keys"),
            ssh_port: Some(1),
            sshd_config: dir.join("sshd_config"),
            user: "carol".into(),
            home: dir.to_owned(),
        }
    }

    #[test]
    fn explains_sshd_settings_that_stop_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        fs::write(
            &options.sshd_config,
            "AllowStreamLocalForwarding remote\nDisableForwarding yes\nPubkeyAuthentication no\n\
             AuthorizedKeysFile /etc/keys/%u\nAllowUsers alice\nDenyUsers c*\n",
        )
        .unwrap();
        let findings = check_sshd_config(&SshdConfig::read(&options.sshd_config), &options);
        let details: Vec<&str> = findings.iter().map(|f| f.detail.as_str()).collect();
        assert_eq!(findings.len(), 6, "{details:#?}");
        assert!(details[0].starts_with("AllowStreamLocalForwarding remote"));
        assert_eq!(findings[3].level, Level::Warn);
        assert!(details[4].contains("AllowUsers does not include carol"));
        assert!(details[5].contains("DenyUsers includes carol"));

        fs::write(
            &options.sshd_config,
            "AuthorizedKeysFile %h/.ssh/authorized_keys\nAllowUsers car?l\n",
        )
        .unwrap();
        let findings = check_sshd_config(&SshdConfig::read(&options.sshd_config), &options);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].level, Level::Ok);
        let unreadable = check_sshd_config(&Err("cannot read".into()), &options);
        assert_eq!(unreadable[0].level, Level::Warn);
    }

    #[test]
    fn checks_key_permissions_and_restrictions() {
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let none = check_authorized_keys(&options);
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].level, Level::Warn, "{none:?}");

        let key = kelpie_core::ssh::DevicePublicKey::parse(
            &kelpie_core::ssh::ClientKey::generate("phone")
                .unwrap()
                .public_openssh(),
        )
        .unwrap();
        devices::authorize(&options.authorized_keys, &key).unwrap();
        let fine = check_authorized_keys(&options);
        assert_eq!(fine.len(), 1);
        assert_eq!(fine[0].level, Level::Ok, "{fine:?}");

        // A device line someone loosened, and a group-writable ~/.ssh.
        let text = fs::read_to_string(&options.authorized_keys).unwrap();
        fs::write(&options.authorized_keys, text.replacen(KEY_OPTIONS, "", 1)).unwrap();
        let ssh_dir = options.authorized_keys.parent().unwrap();
        fs::set_permissions(ssh_dir, fs::Permissions::from_mode(0o770)).unwrap();
        let bad = check_authorized_keys(&options);
        assert_eq!(bad.len(), 2, "{bad:#?}");
        assert_eq!(bad[0].level, Level::Warn);
        assert!(bad[0].detail.contains("lets your group in"));
        assert_eq!(bad[1].level, Level::Fail);
        assert!(bad[1].detail.contains("able to open a shell: phone"));
        // Anyone may write: sshd refuses the keys everywhere.
        fs::set_permissions(ssh_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let open = check_authorized_keys(&options);
        assert_eq!(open[0].level, Level::Fail, "{open:#?}");
        assert!(open[0].detail.contains("lets anyone in"));
    }

    #[test]
    fn expands_authorized_keys_paths_and_wildcards() {
        let home = Path::new("/home/carol");
        assert_eq!(
            expand_keys_path(".ssh/authorized_keys", "carol", home),
            home.join(".ssh/authorized_keys")
        );
        assert_eq!(
            expand_keys_path("/etc/ssh/keys/%u", "carol", home),
            PathBuf::from("/etc/ssh/keys/carol")
        );
        assert_eq!(
            expand_keys_path("%h/k%%", "carol", home),
            PathBuf::from("/home/carol/k%")
        );
        assert!(wildcard("*.conf", "10-kelpie.conf"));
        assert!(!wildcard("*.conf", "notes.txt"));
        assert!(wildcard("c?rol", "carol"));
    }

    #[tokio::test]
    async fn reports_a_missing_configuration_and_unreachable_services() {
        let dir = tempfile::tempdir().unwrap();
        let findings = run(&options(dir.path())).await;
        let by_topic = |t: &str| findings.iter().find(|f| f.topic == t).unwrap();
        assert_eq!(by_topic("configuration").level, Level::Fail);
        assert_eq!(by_topic("sshd").level, Level::Fail);
        assert!(by_topic("sshd").fix.is_some());
    }
}
