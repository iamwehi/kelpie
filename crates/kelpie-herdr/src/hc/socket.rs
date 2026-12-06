//! Locating herdr-core's socket.

use std::path::{Path, PathBuf};

/// Set by herdr-core inside its terminals: the socket of the core that runs them.
pub const ENV_SOCKET: &str = "HC_TERMINAL_SOCKET";

/// The socket: `explicit` if given, else `HC_TERMINAL_SOCKET`, else the default core's,
/// `$XDG_STATE_HOME/herdr-core/default/default.sock` (`~/.local/state/...` without it). `None` if
/// there is no home directory.
pub fn resolve(explicit: Option<&Path>) -> Option<PathBuf> {
    resolve_with(explicit, |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

fn resolve_with(explicit: Option<&Path>, env: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_owned());
    }
    if let Some(path) = env(ENV_SOCKET) {
        return Some(path);
    }
    let state = match env("XDG_STATE_HOME") {
        Some(dir) => dir,
        None => std::env::home_dir()?.join(".local").join("state"),
    };
    Some(
        state
            .join("herdr-core")
            .join("default")
            .join("default.sock"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_then_env_then_state_dir() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| PathBuf::from(v))
            }
        };
        let vars = &[(ENV_SOCKET, "/env.sock"), ("XDG_STATE_HOME", "/state")];
        assert_eq!(
            resolve_with(Some(Path::new("/x.sock")), env(vars)),
            Some("/x.sock".into())
        );
        assert_eq!(resolve_with(None, env(vars)), Some("/env.sock".into()));
        assert_eq!(
            resolve_with(None, env(&[("XDG_STATE_HOME", "/state")])),
            Some("/state/herdr-core/default/default.sock".into())
        );
    }
}
