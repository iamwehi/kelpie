//! Locating herdr's API socket (`docs/VERIFY.md` §1.1).

use std::path::{Path, PathBuf};

/// Environment variable naming the socket directly.
pub const ENV_SOCKET_PATH: &str = "HERDR_SOCKET_PATH";
/// Environment variable naming the session (`default` = the default session).
pub const ENV_SESSION: &str = "HERDR_SESSION";

/// Where to look for the socket, highest priority first.
#[derive(Debug, Default, Clone)]
pub struct SocketLookup<'a> {
    /// Explicit socket path (bridge config).
    pub path: Option<&'a Path>,
    /// Session name (bridge config).
    pub session: Option<&'a str>,
}

/// Resolves the socket path in herdr's own order: explicit path, explicit session,
/// `HERDR_SOCKET_PATH`, `HERDR_SESSION`, then the default session. `None` if no home or config
/// directory can be determined.
pub fn resolve(lookup: &SocketLookup<'_>) -> Option<PathBuf> {
    resolve_with(lookup, |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

fn resolve_with(
    lookup: &SocketLookup<'_>,
    env: impl Fn(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = lookup.path {
        return Some(path.to_owned());
    }
    let session = match lookup.session {
        Some(session) => Some(session.to_owned()),
        None => {
            if let Some(path) = env(ENV_SOCKET_PATH) {
                return Some(path);
            }
            env(ENV_SESSION).map(|s| s.to_string_lossy().into_owned())
        }
    };
    let config = match env("XDG_CONFIG_HOME") {
        Some(dir) => dir,
        None => std::env::home_dir()?.join(".config"),
    };
    let herdr = config.join("herdr");
    Some(match session.as_deref() {
        None | Some("default") => herdr.join("herdr.sock"),
        Some(name) => herdr.join("sessions").join(name).join("herdr.sock"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| PathBuf::from(v))
        }
    }

    #[test]
    fn follows_herdr_precedence() {
        let vars = [
            ("XDG_CONFIG_HOME", "/cfg"),
            (ENV_SOCKET_PATH, "/env.sock"),
            (ENV_SESSION, "envsess"),
        ];
        let explicit = SocketLookup {
            path: Some(Path::new("/x.sock")),
            session: Some("s"),
        };
        assert_eq!(
            resolve_with(&explicit, env(&vars)).unwrap(),
            Path::new("/x.sock")
        );

        let session = SocketLookup {
            path: None,
            session: Some("work"),
        };
        assert_eq!(
            resolve_with(&session, env(&vars)).unwrap(),
            Path::new("/cfg/herdr/sessions/work/herdr.sock")
        );

        let none = SocketLookup::default();
        assert_eq!(
            resolve_with(&none, env(&vars)).unwrap(),
            Path::new("/env.sock")
        );

        let vars = [("XDG_CONFIG_HOME", "/cfg"), (ENV_SESSION, "default")];
        assert_eq!(
            resolve_with(&none, env(&vars)).unwrap(),
            Path::new("/cfg/herdr/herdr.sock")
        );
    }

    #[test]
    fn explicit_default_session_outranks_socket_env() {
        let vars = [
            ("XDG_CONFIG_HOME", "/cfg"),
            (ENV_SOCKET_PATH, "/env.sock"),
            (ENV_SESSION, "work"),
        ];
        let lookup = SocketLookup {
            path: None,
            session: Some("default"),
        };
        assert_eq!(
            resolve_with(&lookup, env(&vars)).unwrap(),
            Path::new("/cfg/herdr/herdr.sock")
        );
    }

    #[test]
    fn env_session_and_xdg_default_without_herdr_vars() {
        let none = SocketLookup::default();
        let vars = [("XDG_CONFIG_HOME", "/cfg"), (ENV_SESSION, "work")];
        assert_eq!(
            resolve_with(&none, env(&vars)).unwrap(),
            Path::new("/cfg/herdr/sessions/work/herdr.sock")
        );

        let vars = [("XDG_CONFIG_HOME", "/cfg")];
        assert_eq!(
            resolve_with(&none, env(&vars)).unwrap(),
            Path::new("/cfg/herdr/herdr.sock")
        );
    }
}
