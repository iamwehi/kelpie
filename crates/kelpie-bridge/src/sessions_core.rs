//! Sessions on herdr-core: an agent in a new terminal that the desktop app shows.
//!
//! The terminal carries the app's `herdr.space` and `herdr.tab` labels: a space id the app does
//! not know becomes a new space, a new tab id a new tab (the app's docs: "a terminal with those
//! labels shows up there"). It runs the agent the way the app's own launcher does: through the
//! user's login shell, which stays when the agent ends. Closing ends the terminal's program; the
//! app then closes its pane, and its tab or space when nothing else is there.
//!
//! A plain shell ([`SHELL`]) is the user's login shell in such a terminal, with a
//! [`SESSION_LABEL`] that lists it among the agents and lets the app close it.

use std::{collections::BTreeMap, time::Duration};

use futures_util::future::join_all;
use kelpie_herdr::hc::{self, LAYOUT_DOC, Notification, RunParams, SubscribeParams, Terminal};
use kelpie_proto::{SHELL, SessionOptions, SessionStarted, WorkspaceRef};
use rand::RngExt;
use tokio::time::Instant;

use crate::{
    nanocode,
    sessions::{Closed, MAX_DIRECTORIES, SessionError},
    sync_core::{Layout, Model},
};

/// Agents that can be started on herdr-core, by Kelpie's name, and how to start them (as the
/// desktop app does: Codex without its shared daemon, Cursor's CLI is `agent`). nanocode is
/// `nanocode`, not its `nc` alias, which a shell may take for netcat.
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
    (nanocode::AGENT, &["nanocode"]),
];

/// Agents given their first prompt on their command line (after `--`, so it is never taken for
/// an option): they report no status to wait for before typing it.
const PROMPT_ARGUMENT: &[&str] = &[nanocode::AGENT];

/// How long the installation check may take (a login shell reads the user's profile).
pub(crate) const CHECK_WITHIN: Duration = Duration::from_secs(15);

/// Label of the terminals of plain shells started from the app; its value is [`SHELL`].
pub(crate) const SESSION_LABEL: &str = "kelpie.session";

/// Whether `terminal` is a plain shell started from the app.
pub(crate) fn is_shell(terminal: &Terminal) -> bool {
    terminal.labels.get(SESSION_LABEL).map(String::as_str) == Some(SHELL)
}

fn command_of(agent: &str) -> Option<&'static [&'static str]> {
    CORE_AGENTS
        .iter()
        .find(|(name, _)| *name == agent)
        .map(|(_, command)| *command)
}

/// Shells that understand `-c '"$@"; exec "$0" -i' shell cmd...`.
pub(crate) fn is_posix_shell(shell: &str) -> bool {
    let name = std::path::Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
}

pub(crate) fn user_shell() -> String {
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
pub(crate) fn shell_flags() -> (&'static str, &'static str) {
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

/// The user's shell on its own: a login shell on macOS (as Terminal opens), else interactive.
fn shell_alone(shell: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec![shell.to_owned(), "-l".to_owned()]
    } else {
        vec![shell.to_owned()]
    }
}

/// Of `agents`, those whose command the user's shell finds; `None` when no check could run.
/// An agent whose check did not answer (too slow) is kept: better offered than hidden.
pub(crate) async fn installed(core: &hc::Client, agents: &[String]) -> Option<Vec<String>> {
    let shell = user_shell();
    let checks = agents.iter().filter_map(|agent| {
        let argv = install_check(&shell, command_of(agent)?[0]);
        Some(async move { (agent, core.exec(&argv, CHECK_WITHIN).await) })
    });
    let results = join_all(checks).await;
    if !results.is_empty() && results.iter().all(|(_, r)| r.is_err()) {
        return None;
    }
    Some(
        results
            .into_iter()
            .filter(|(_, result)| !matches!(result, Ok(Some(code)) if *code != 0))
            .map(|(agent, _)| agent.clone())
            .collect(),
    )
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
    // Named as the app shows them: from its terminals' `where` labels before the folder.
    let mut model = Model::new(layout, Some(home.clone()));
    for terminal in terminals {
        model.upsert(terminal);
    }
    let workspaces = model
        .spaces()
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
        models: BTreeMap::new(),
        profiles: BTreeMap::new(),
    })
}

pub(crate) async fn start(
    core: &hc::Client,
    agent: &str,
    args: &[String],
    cwd: &str,
    workspace_id: Option<&str>,
    prompt: Option<&str>,
    ready_within: Duration,
) -> Result<SessionStarted, SessionError> {
    let command = command_of(agent).ok_or_else(|| SessionError::AgentNotAllowed(agent.into()))?;
    let space = space_for(core, workspace_id).await?;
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
    let mut argv: Vec<&str> = [
        command,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    ]
    .concat();
    let prompt_argument = PROMPT_ARGUMENT.contains(&agent);
    if let (true, Some(text)) = (prompt_argument, prompt) {
        argv.extend(["--", text]);
    }
    let terminal = core
        .run(&RunParams {
            argv: launcher(&shell, &argv),
            cwd: Some(cwd.to_owned()),
            labels,
            keep: true,
            no_parent: true,
            no_notify: true,
        })
        .await?;
    let address = terminal.address.clone();
    if prompt_argument {
        // Never log the directory or the prompt.
        tracing::info!(%agent, pane = %address, "session started");
        return Ok(SessionStarted {
            pane_id: address,
            workspace_id: space,
            ready: true,
            prompted: prompt.is_some(),
        });
    }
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

/// `workspace_id` when the app has that space, else a new space's id.
async fn space_for(core: &hc::Client, workspace_id: Option<&str>) -> Result<String, SessionError> {
    match workspace_id {
        Some(id) => {
            let layout = Layout::parse(&core.doc_get(LAYOUT_DOC).await?.value);
            if !layout.has_space(id) {
                return Err(SessionError::NoWorkspace);
            }
            Ok(id.to_owned())
        }
        None => Ok(new_id("sp")),
    }
}

/// Starts the user's shell in a new tab (of `workspace_id`, or of a new space).
pub(crate) async fn start_shell(
    core: &hc::Client,
    cwd: &str,
    workspace_id: Option<&str>,
) -> Result<SessionStarted, SessionError> {
    let space = space_for(core, workspace_id).await?;
    let labels = BTreeMap::from([
        (hc::SPACE_LABEL.to_owned(), space.clone()),
        (hc::TAB_LABEL.to_owned(), new_id("tb")),
        (SESSION_LABEL.to_owned(), SHELL.to_owned()),
    ]);
    let terminal = core
        .run(&RunParams {
            argv: shell_alone(&user_shell()),
            cwd: Some(cwd.to_owned()),
            labels,
            keep: true,
            no_parent: true,
            no_notify: true,
        })
        .await?;
    tracing::info!(pane = %terminal.address, "shell started");
    Ok(SessionStarted {
        pane_id: terminal.address,
        workspace_id: space,
        ready: true,
        prompted: false,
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

/// Ends the agent in terminal `address`, or a shell started from the app. Other terminals
/// without an agent (the user's own shells) are refused.
pub(crate) async fn close(core: &hc::Client, address: &str) -> Result<Closed, SessionError> {
    let terminal = match core.get(address).await {
        Ok(terminal) => terminal,
        Err(e) if e.kind() == Some("not_found") => return Err(SessionError::NoPane),
        Err(e) => return Err(e.into()),
    };
    if !terminal.is_live() || (terminal.status.is_none() && !is_shell(&terminal)) {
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
        // Kelpie's names are herdr's, but for agents herdr does not know (whose names are their
        // programs').
        assert!(CORE_AGENTS.iter().all(|(name, command)| {
            kelpie_herdr::launch::AGENT_KINDS.contains(name) || command == &[*name]
        }));
        assert!(!kelpie_herdr::launch::AGENT_KINDS.contains(&nanocode::AGENT));
    }
}
