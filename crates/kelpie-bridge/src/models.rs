//! Starting an agent with another model than its default: the flag each agent takes, and the
//! models to suggest, read from the agent's own settings on this host. Also Hermes' profiles
//! (`hermes -p <name>`): each a home of its own, `~/.hermes/profiles/<name>`, beside the default
//! one, `~/.hermes`.
//!
//! Suggestions are only that: the app accepts any name, and the agent says whether it knows it.
//! The settings files are the agents' own and change between versions; whatever cannot be read
//! is skipped.

use std::{
    fs,
    path::{Path, PathBuf},
};

use kelpie_proto::MAX_MODEL_NAME;
use serde_json::Value;

/// Agents that take a model on their command line, by Kelpie's name, and the flag.
const MODEL_FLAGS: &[(&str, &str)] = &[
    ("claude", "--model"),
    ("codex", "--model"),
    ("opencode", "--model"),
    ("pi", "--model"),
    ("gemini", "--model"),
    ("cursor", "--model"),
    ("copilot", "--model"),
    ("qwen", "--model"),
    ("hermes", "--model"),
    ("nanocode", "--model"),
];

/// Claude Code's aliases for the latest models (`claude --help`).
const CLAUDE_ALIASES: &[&str] = &["fable", "opus", "sonnet", "haiku"];

/// Most models suggested per agent.
const MAX_SUGGESTIONS: usize = 12;

/// The profile that is Hermes' home itself.
const HERMES_DEFAULT_PROFILE: &str = "default";
/// Most Hermes profiles offered.
const MAX_PROFILES: usize = 32;

/// The flag that starts `agent` with a profile, if it has profiles.
pub(crate) fn profile_flag(agent: &str) -> Option<&'static str> {
    (agent == "hermes").then_some("-p")
}

/// Hermes' rule for profile names: lowercase letters, digits, `-` and `_`, starting with a letter
/// or digit, up to 64 characters.
fn is_profile_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The flag that gives `agent` its model, if it takes one.
pub(crate) fn flag(agent: &str) -> Option<&'static str> {
    MODEL_FLAGS
        .iter()
        .find(|(name, _)| *name == agent)
        .map(|(_, flag)| *flag)
}

/// Whether `name` can be passed as a model: letters, digits and `._:/@+=,-`, not starting with
/// `-`; with `brackets`, also `[` and `]` (`opus[1m]`), which a shell would take as a pattern.
pub(crate) fn is_valid(name: &str, brackets: bool) -> bool {
    (1..=MAX_MODEL_NAME).contains(&name.len())
        && !name.starts_with('-')
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || "._:/@+=,-".contains(c)
                || (brackets && (c == '[' || c == ']'))
        })
}

/// Where the agents keep their settings: the user's home, or a test's.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    home: Option<PathBuf>,
    /// The environment's overrides of the agents' directories are followed only for the real
    /// home.
    env: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            home: dirs::home_dir(),
            env: true,
        }
    }
}

impl Settings {
    /// Settings read under `home` only.
    pub(crate) fn under(home: impl Into<PathBuf>) -> Self {
        Self {
            home: Some(home.into()),
            env: false,
        }
    }

    /// `$var` when it is set (and followed), else `default` under the home.
    fn dir(&self, var: &str, default: &str) -> Option<PathBuf> {
        let from_env = self
            .env
            .then(|| std::env::var_os(var))
            .flatten()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        from_env.or_else(|| self.home.as_ref().map(|home| home.join(default)))
    }

    /// Models to suggest for `agent`, most likely first.
    pub(crate) fn suggestions(&self, agent: &str) -> Vec<String> {
        let found = match agent {
            "claude" => self.claude(),
            "codex" => self.codex(),
            "opencode" => self.opencode(),
            "pi" => self.pi(),
            "hermes" => self.hermes(),
            "nanocode" => self.nanocode(),
            _ => Vec::new(),
        };
        let mut models: Vec<String> = Vec::new();
        for model in found {
            if is_valid(&model, true) && !models.contains(&model) {
                models.push(model);
            }
        }
        models.truncate(MAX_SUGGESTIONS);
        models
    }

    /// The model in Claude Code's settings, then its aliases.
    fn claude(&self) -> Vec<String> {
        let dir = self.dir("CLAUDE_CONFIG_DIR", ".claude");
        let configured = dir
            .and_then(|dir| json(&dir.join("settings.json")))
            .and_then(|settings| settings.get("model")?.as_str().map(str::to_owned));
        configured
            .into_iter()
            .chain(CLAUDE_ALIASES.iter().map(|a| (*a).to_owned()))
            .collect()
    }

    /// The model in Codex's `config.toml`, then those of its model cache.
    fn codex(&self) -> Vec<String> {
        let Some(dir) = self.dir("CODEX_HOME", ".codex") else {
            return Vec::new();
        };
        let configured = fs::read_to_string(dir.join("config.toml"))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .and_then(|config| config.get("model")?.as_str().map(str::to_owned));
        let cached = json(&dir.join("models_cache.json"))
            .and_then(|cache| cache.get("models")?.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|model| model.get("slug")?.as_str().map(str::to_owned));
        configured.into_iter().chain(cached).collect()
    }

    /// opencode's favourite models, then its recent ones (`provider/model`).
    fn opencode(&self) -> Vec<String> {
        let Some(state) = self.dir("XDG_STATE_HOME", ".local/state") else {
            return Vec::new();
        };
        let Some(models) = json(&state.join("opencode/model.json")) else {
            return Vec::new();
        };
        ["favorite", "recent"]
            .iter()
            .filter_map(|key| models.get(key)?.as_array())
            .flatten()
            .filter_map(|model| {
                let provider = model.get("providerID")?.as_str()?;
                let id = model.get("modelID")?.as_str()?;
                Some(format!("{provider}/{id}"))
            })
            .collect()
    }

    /// pi's default model, then those it cycles through.
    fn pi(&self) -> Vec<String> {
        let dir = self.dir("PI_CODING_AGENT_DIR", ".pi/agent");
        let Some(settings) = dir.and_then(|dir| json(&dir.join("settings.json"))) else {
            return Vec::new();
        };
        let default = settings.get("defaultModel").and_then(Value::as_str);
        let enabled = settings
            .get("enabledModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        default
            .into_iter()
            .chain(enabled)
            .map(str::to_owned)
            .collect()
    }

    /// The default model in each Hermes profile's `config.yaml`, the profile used by default
    /// first.
    fn hermes(&self) -> Vec<String> {
        let Some(root) = self.hermes_root() else {
            return Vec::new();
        };
        self.profiles("hermes")
            .iter()
            .filter_map(|profile| {
                let home = hermes_home(&root, profile);
                let text = fs::read_to_string(home.join("config.yaml")).ok()?;
                hermes_default_model(&text)
            })
            .collect()
    }

    /// The model saved with `nanocode default`.
    fn nanocode(&self) -> Vec<String> {
        let dir = self.dir("NANOCODE_HOME", ".nanocode");
        dir.and_then(|dir| json(&dir.join("defaults.json")))
            .and_then(|defaults| defaults.get("model")?.as_str().map(str::to_owned))
            .into_iter()
            .collect()
    }

    /// Hermes' root: `$HERMES_HOME` (the root above it when it names a profile), else
    /// `~/.hermes`.
    fn hermes_root(&self) -> Option<PathBuf> {
        let dir = self.dir("HERMES_HOME", ".hermes")?;
        let parent = dir.parent().filter(|p| p.ends_with("profiles"));
        Some(
            parent
                .and_then(Path::parent)
                .map_or(dir.clone(), Path::to_path_buf),
        )
    }

    /// The profiles `agent` can be started with, the one it uses without being told first; empty
    /// when it has none.
    pub(crate) fn profiles(&self, agent: &str) -> Vec<String> {
        if profile_flag(agent).is_none() {
            return Vec::new();
        }
        let Some(root) = self.hermes_root() else {
            return Vec::new();
        };
        if !root.is_dir() {
            return Vec::new();
        }
        let mut named: Vec<String> = fs::read_dir(root.join("profiles"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_profile_name(name) && name != HERMES_DEFAULT_PROFILE)
            .collect();
        named.sort();
        // `hermes profile use` makes one the default (`active_profile`).
        let active = fs::read_to_string(root.join("active_profile"))
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| named.contains(name));
        let mut profiles: Vec<String> = active.iter().cloned().collect();
        for name in std::iter::once(HERMES_DEFAULT_PROFILE.to_owned()).chain(named) {
            if !profiles.contains(&name) {
                profiles.push(name);
            }
        }
        profiles.truncate(MAX_PROFILES);
        profiles
    }
}

/// The home of Hermes profile `profile` under `root`.
fn hermes_home(root: &Path, profile: &str) -> PathBuf {
    if profile == HERMES_DEFAULT_PROFILE {
        root.to_owned()
    } else {
        root.join("profiles").join(profile)
    }
}

/// `path` as JSON, if it is.
fn json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// The model of a Hermes `config.yaml`: `model: name`, or `default:` (or `model:`) in a
/// `model:` block. Read by lines: only this simple form is understood.
fn hermes_default_model(config: &str) -> Option<String> {
    let mut lines = config.lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("model:") else {
            continue;
        };
        if let Some(value) = scalar(rest) {
            return Some(value);
        }
        for line in lines.by_ref() {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            if !line.starts_with([' ', '\t']) {
                return None;
            }
            let line = line.trim_start();
            if let Some(rest) = line
                .strip_prefix("default:")
                .or_else(|| line.strip_prefix("model:"))
            {
                return scalar(rest);
            }
        }
        return None;
    }
    None
}

/// A YAML scalar on one line, without quotes or a trailing comment.
fn scalar(text: &str) -> Option<String> {
    let text = text.trim();
    let text = match text.chars().next()? {
        quote @ ('"' | '\'') => text[1..].split(quote).next()?,
        _ => text.split(" #").next()?.trim(),
    };
    Some(text.to_owned()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn names_that_a_shell_would_not_reinterpret() {
        for ok in [
            "opus",
            "claude-opus-5-5",
            "anthropic/claude-sonnet-5.5",
            "gpt-5.5:high",
        ] {
            assert!(is_valid(ok, false), "{ok}");
        }
        for bad in ["", "-x", "a b", "a;b", "$(x)", "a'b", "opus[1m]"] {
            assert!(!is_valid(bad, false), "{bad}");
        }
        assert!(is_valid("opus[1m]", true));
        assert!(!is_valid(&"m".repeat(MAX_MODEL_NAME + 1), true));
    }

    #[test]
    fn suggestions_come_from_each_agents_settings() {
        let home = tempfile::tempdir().unwrap();
        let settings = Settings::under(home.path());
        assert_eq!(settings.suggestions("claude"), CLAUDE_ALIASES);
        assert!(settings.suggestions("codex").is_empty());
        assert!(settings.suggestions("gemini").is_empty());

        write(
            &home.path().join(".claude/settings.json"),
            r#"{"model": "opus[1m]"}"#,
        );
        assert_eq!(
            settings.suggestions("claude"),
            ["opus[1m]", "fable", "opus", "sonnet", "haiku"]
        );
        write(
            &home.path().join(".codex/config.toml"),
            "model = \"gpt-5.5\"\n[profiles.x]\nmodel = \"other\"\n",
        );
        write(
            &home.path().join(".codex/models_cache.json"),
            r#"{"models": [{"slug": "gpt-5.5"}, {"slug": "gpt-5.5-mini"}]}"#,
        );
        assert_eq!(settings.suggestions("codex"), ["gpt-5.5", "gpt-5.5-mini"]);
        write(
            &home.path().join(".local/state/opencode/model.json"),
            r#"{"recent": [{"providerID": "anthropic", "modelID": "claude-fable-5-2"},
                           {"providerID": "x", "modelID": "bad model"}],
                "favorite": [{"providerID": "opencode", "modelID": "deepseek-v4-pro"}]}"#,
        );
        assert_eq!(
            settings.suggestions("opencode"),
            ["opencode/deepseek-v4-pro", "anthropic/claude-fable-5-2"]
        );
        write(
            &home.path().join(".pi/agent/settings.json"),
            r#"{"defaultModel": "claude-sonnet-5-5", "enabledModels": ["claude-sonnet-5-5", "gpt-5.5"]}"#,
        );
        assert_eq!(settings.suggestions("pi"), ["claude-sonnet-5-5", "gpt-5.5"]);
        write(
            &home.path().join(".hermes/config.yaml"),
            "# Hermes\nmodel:\n  # the default\n  default: \"anthropic/claude-opus-5.5\"\n  provider: auto\n",
        );
        assert_eq!(
            settings.suggestions("hermes"),
            ["anthropic/claude-opus-5.5"]
        );
        assert!(settings.suggestions("nanocode").is_empty());
        write(
            &home.path().join(".nanocode/defaults.json"),
            r#"{"harness": "claude", "model": "claude-sonnet-5-5"}"#,
        );
        assert_eq!(settings.suggestions("nanocode"), ["claude-sonnet-5-5"]);
    }

    #[test]
    fn hermes_profiles_the_active_one_first() {
        let home = tempfile::tempdir().unwrap();
        let settings = Settings::under(home.path());
        assert!(settings.profiles("hermes").is_empty());
        let root = home.path().join(".hermes");
        write(&root.join("config.yaml"), "model: base/m\n");
        assert_eq!(settings.profiles("hermes"), ["default"]);
        for name in ["work", "coder", ".deleted", "Bad Name"] {
            fs::create_dir_all(root.join("profiles").join(name)).unwrap();
        }
        write(
            &root.join("profiles/work/config.yaml"),
            "model:\n  default: work/m\n",
        );
        assert_eq!(settings.profiles("hermes"), ["default", "coder", "work"]);
        write(&root.join("active_profile"), "work\n");
        assert_eq!(settings.profiles("hermes"), ["work", "default", "coder"]);
        assert_eq!(settings.suggestions("hermes"), ["work/m", "base/m"]);
        assert!(settings.profiles("claude").is_empty());
    }

    #[test]
    fn hermes_config_forms() {
        assert_eq!(
            hermes_default_model("model: x/y # note\n").as_deref(),
            Some("x/y")
        );
        assert_eq!(
            hermes_default_model("model:\n  model: 'a'\n").as_deref(),
            Some("a")
        );
        assert_eq!(
            hermes_default_model("model:\n  provider: auto\nother:\n  default: no\n"),
            None
        );
        assert_eq!(hermes_default_model("agent:\n  model: nested\n"), None);
    }
}
