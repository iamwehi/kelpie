//! Sessions on herdr-core: an agent in a new terminal that the desktop app shows.
//!
//! The terminal carries the app's `herdr.space` and `herdr.tab` labels: a space id the app does
//! not know becomes a new space, a new tab id a new tab (the app's docs: "a terminal with those
//! labels shows up there"). It runs the agent the way the app's own launcher does: through the
//! user's login shell, which stays when the agent ends. Closing ends the terminal's program; the
//! app then closes its pane, and its tab or space when nothing else is there.

use std::{collections::BTreeMap, time::Duration};

use kelpie_herdr::hc::{self, LAYOUT_DOC, Notification, RunParams, SubscribeParams, Terminal};
use kelpie_proto::{SessionOptions, SessionStarted, WorkspaceRef};
use rand::RngExt;
use tokio::time::Instant;

use crate::{
    sessions::{Closed, MAX_DIRECTORIES, SessionError},
    sync_core::Layout,
};

/// Agents that can be started on herdr-core, by Kelpie's name, and how to start them (as the
/// desktop app does: Codex without its shared daemon, Cursor's CLI is `agent`).
pub(crate) const CORE_AGENTS: &[(&str, &[&str])] = &[
    ("claude", &["claude"]),
    ("codex", &["codex", "--no-daemon"]),
    ("opencode", &["opencode"]),
    ("pi", &["pi"]),
    ("gemini", &["gemini"]),
    ("cursor", &["agent"]),
    ("copilot", &["copilot"]),
    ("amp", &["amp"]),
    ("droid", &["droid"]),
    ("hermes", &["hermes"]),
    ("qwen", &["qwen"]),
    ("kimi", &["kimi"]),
];

/// How long the installation check may take (a login shell reads the user's profile).
const CHECK_WITHIN: Duration = Duration::from_secs(15);

fn command_of(agent: &str) -> Option<&'static [&'static str]> {
    CORE_AGENTS
        .iter()
        .find(|(name, _)| *name == agent)
        .map(|(_, command)| *command)
}

/// Shells that understand `-c '"$@"; exec "$0" -i' shell cmd...`.
fn is_posix_shell(shell: &str) -> bool {
    let name = std::path::Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
}

fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "/bin/zsh".into()
            } else {
                "/bin/sh".into()
            }
        })
}

/// Shell flags: on macOS a login shell, like Terminal and the desktop app; elsewhere an
/// interactive one.
fn shell_flags() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        ("-lic", "-li")
    } else {
        ("-ic", "-i")
    }
}

/// `command` run through `shell`, leaving the shell when it ends.
pub(crate) fn launcher(shell: &str, command: &[&str]) -> Vec<String> {
    if !is_posix_shell(shell) {
        return command.iter().map(|s| (*s).to_owned()).collect();
    }
    let (run, stay) = shell_flags();
    let mut argv = vec![
        shell.to_owned(),
        run.to_owned(),
        format!("\"$@\"; exec \"$0\" {stay}"),
        shell.to_owned(),
    ];
    argv.extend(command.iter().map(|s| (*s).to_owned()));
    argv
}

/// Exits 0 when `program` is found the way [`launcher`] would find it.
pub(crate) fn install_check(shell: &str, program: &str) -> Vec<String> {
    let (shell, flags) = if is_posix_shell(shell) {
        (shell, shell_flags().0)
    } else {
        ("/bin/sh", "-c")
    };
    vec![
        shell.to_owned(),
        flags.to_owned(),
        "command -v \"$1\" >/dev/null 2>&1".to_owned(),
        shell.to_owned(),
        program.to_owned(),
    ]
}

fn new_id(prefix: &str) -> String {
    let id: [u8; 16] = rand::rng().random();
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

fn home() -> String {
    dirs::home_dir()
        .unwrap_or_else(|| "/".into())
        .to_string_lossy()
        .into_owned()
}

pub(crate) async fn options(
    core: &hc::Client,
    agents: Vec<String>,
) -> Result<SessionOptions, SessionError> {
    let home = home();
    let mut terminals = core.list().await?;
    // Local terminals only (a connected machine's folders are not here), newest first.
    terminals.retain(|t| !t.address.contains('/'));
    terminals.sort_by_key(|t| std::cmp::Reverse(t.created_ms));
    let mut directories: Vec<String> = Vec::new();
    for terminal in &terminals {
        let dir = terminal
            .foreground
            .as_ref()
            .map_or(&terminal.cwd, |f| &f.cwd);
        if !dir.is_empty() && !directories.contains(dir) {
            directories.push(dir.clone());
        }
    }
    directories.truncate(MAX_DIRECTORIES - 1);
    if !directories.contains(&home) {
        directories.push(home.clone());
    }
    let layout = Layout::parse(&core.doc_get(LAYOUT_DOC).await?.value);
    let workspaces = layout
        .spaces(Some(&home))
        .into_iter()
        .map(|(workspace_id, label)| WorkspaceRef {
            workspace_id,
            label,
        })
        .collect();
    Ok(SessionOptions {
        agents,
        directories,
        home,
        workspaces,
    })
}

pub(crate) async fn start(
    core: &hc::Client,
    agent: &str,
    cwd: &str,
    workspace_id: Option<&str>,
    prompt: Option<&str>,
    ready_within: Duration,
) -> Result<SessionStarted, SessionError> {
    let command = command_of(agent).ok_or_else(|| SessionError::AgentNotAllowed(agent.into()))?;
    let space = match workspace_id {
        Some(id) => {
            let layout = Layout::parse(&core.doc_get(LAYOUT_DOC).await?.value);
            if !layout.has_space(id) {
                return Err(SessionError::NoWorkspace);
            }
            id.to_owned()
        }
        None => new_id("sp"),
    };
    let shell = user_shell();
    let installed = core
        .exec(&install_check(&shell, command[0]), CHECK_WITHIN)
        .await?;
    if installed != Some(0) {
        return Err(SessionError::NotInstalled(agent.into()));
    }
    let labels = BTreeMap::from([
        (hc::SPACE_LABEL.to_owned(), space.clone()),
        (hc::TAB_LABEL.to_owned(), new_id("tb")),
    ]);
    let terminal = core
        .run(&RunParams {
            argv: launcher(&shell, command),
            cwd: Some(cwd.to_owned()),
            labels,
            keep: true,
            no_parent: true,
            no_notify: true,
        })
        .await?;
    let address = terminal.address.clone();
    let ready = wait_ready(core, terminal, ready_within).await;
    let mut prompted = false;
    if let (true, Some(text)) = (ready, prompt) {
        match core.send(&address, text, false).await {
            Ok(()) => prompted = true,
            Err(error) => tracing::warn!(%error, pane = %address, "first prompt not sent"),
        }
    }
    // Never log the directory or the prompt.
    tracing::info!(%agent, pane = %address, ready, prompted, "session started");
    Ok(SessionStarted {
        pane_id: address,
        workspace_id: space,
        ready,
        prompted,
    })
}

/// Whether the agent in `terminal` reports itself ready (`idle` or `done`) within `within`.
/// Blocked (a question first), finished, silent or slow: not ready, and the app shows it as it
/// comes up.
async fn wait_ready(core: &hc::Client, terminal: Terminal, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    let params = SubscribeParams {
        terminal: Some(terminal.address.clone()),
        ..SubscribeParams::default()
    };
    let ready = |t: &Terminal| match t.status.as_ref().map(|s| s.state.as_str()) {
        Some("idle" | "done") => Some(true),
        Some("blocked" | "error") => Some(false),
        _ if !t.is_live() => Some(false),
        _ => None,
    };
    let Ok(Ok((snapshot, mut events))) =
        tokio::time::timeout_at(deadline, core.subscribe(&params)).await
    else {
        return false;
    };
    let mut current = snapshot
        .terminals
        .into_iter()
        .find(|t| t.address == terminal.address)
        .unwrap_or(terminal);
    loop {
        if let Some(answer) = ready(&current) {
            return answer;
        }
        let Ok(Ok(notification)) = tokio::time::timeout_at(deadline, events.next()).await else {
            return false;
        };
        let Notification::Event(event) = notification else {
            continue;
        };
        match event.kind.as_str() {
            "status" => {
                current.status = event
                    .data
                    .get("status")
                    .cloned()
                    .and_then(|s| serde_json::from_value(s).ok());
            }
            "finished" | "removed" => current.state = "finished".into(),
            _ => {}
        }
    }
}

/// Ends the agent in terminal `address`. Terminals without an agent (shells) are refused.
pub(crate) async fn close(core: &hc::Client, address: &str) -> Result<Closed, SessionError> {
    let terminal = match core.get(address).await {
        Ok(terminal) => terminal,
        Err(e) if e.kind() == Some("not_found") => return Err(SessionError::NoPane),
        Err(e) => return Err(e.into()),
    };
    if terminal.status.is_none() || !terminal.is_live() {
        return Err(SessionError::NotAnAgent);
    }
    match core.kill(address).await {
        Ok(_) => {}
        Err(e) if e.kind() == Some("not_found") => return Err(SessionError::NoPane),
        Err(e) => return Err(e.into()),
    }
    tracing::info!(pane = %address, "session closed");
    Ok(Closed::Pane)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_run_through_the_login_shell_which_stays() {
        let (run, stay) = shell_flags();
        assert_eq!(
            launcher("/bin/zsh", &["codex", "--no-daemon"]),
            [
                "/bin/zsh".to_owned(),
                run.into(),
                format!("\"$@\"; exec \"$0\" {stay}"),
                "/bin/zsh".into(),
                "codex".into(),
                "--no-daemon".into()
            ]
        );
        assert_eq!(launcher("/usr/bin/fish", &["claude"]), ["claude"]);
        let check = install_check("/usr/bin/fish", "claude");
        assert_eq!(
            (check[0].as_str(), check[4].as_str()),
            ("/bin/sh", "claude")
        );
    }

    #[test]
    fn ids_and_agents() {
        let id = new_id("sp");
        assert!(id.starts_with("sp") && id.len() == 34);
        assert!(
            CORE_AGENTS
                .iter()
                .all(|(name, _)| kelpie_herdr::launch::AGENT_KINDS.contains(name))
        );
    }
}
