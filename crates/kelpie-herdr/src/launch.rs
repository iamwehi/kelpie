//! Starting a supported agent in a fresh shell pane and waiting until it is usable.
//!
//! herdr 0.9.5's `agent.start` only types the launch command and answers at once
//! (`launch_pending: true`); herdr's own CLI then polls until the agent is detected. This module
//! does the same (`docs/VERIFY.md` §1.9): it retries while the new pane's shell is still starting,
//! then polls `agent.get`. It also gives up early when no process ever takes over the pane's
//! foreground, which is what happens when the agent is not installed (the shell prints "command
//! not found" itself), instead of waiting for the whole startup timeout.

use std::time::Duration;

use tokio::time::{Instant, sleep};

use crate::{
    CallError, Client,
    generated::success_response::{AgentInfo, AgentStatus},
};

/// Agent kinds herdr 0.9.x can start (`herdr agent start --kind`).
pub const AGENT_KINDS: &[&str] = &[
    "pi",
    "claude",
    "codex",
    "gemini",
    "cursor",
    "devin",
    "agy",
    "cline",
    "omp",
    "mastracode",
    "opencode",
    "copilot",
    "kimi",
    "kiro",
    "droid",
    "amp",
    "grok",
    "hermes",
    "kilo",
    "qodercli",
    "qwen",
    "letta",
    "maki",
    "muse",
];

/// Whether `name` is a valid herdr agent name (`[a-z][a-z0-9_-]{0,31}`).
pub fn is_valid_agent_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 32
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// How long to wait for each phase.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub poll: Duration,
    /// How long `agent_pane_busy` is retried while a new shell starts.
    pub shell_start: Duration,
    /// How long the launched command has to take over the pane's foreground.
    pub launch: Duration,
    /// How long the agent has to become ready for input.
    pub ready: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(200),
            shell_start: Duration::from_secs(5),
            launch: Duration::from_secs(5),
            ready: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Started {
    /// Ready for a prompt.
    Ready(AgentInfo),
    /// Running, but asking something first (e.g. whether to trust the directory).
    Blocked(AgentInfo),
}

/// Why an agent did not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// A herdr call failed.
    #[error(transparent)]
    Call(#[from] CallError),
    /// The launch command never ran (most likely the agent is not installed).
    #[error("{kind} did not start; is it installed and on the shell's PATH?")]
    NotLaunched { kind: String },
    /// The agent exited before it was ready.
    #[error("{kind} exited before it was ready")]
    Exited { kind: String },
    /// herdr detected a different agent in the pane.
    #[error("expected {expected}, but herdr detected {actual}")]
    KindMismatch { expected: String, actual: String },
    /// Not ready within the deadline.
    #[error("{kind} was not ready within {timeout:?}")]
    TimedOut { kind: String, timeout: Duration },
}

/// Starts agent `kind` named `name` in the shell of `pane_id` and waits until it is ready or
/// blocked.
pub async fn start(
    client: &Client,
    name: &str,
    kind: &str,
    pane_id: &str,
    timing: Timing,
) -> Result<Started, StartError> {
    start_with_args(client, name, kind, &[], pane_id, timing).await
}

/// [`start`], with `args` after the agent's command. herdr types them into the pane's shell:
/// they must not need quoting.
pub async fn start_with_args(
    client: &Client,
    name: &str,
    kind: &str,
    args: &[String],
    pane_id: &str,
    timing: Timing,
) -> Result<Started, StartError> {
    let shell_deadline = Instant::now() + timing.shell_start;
    loop {
        match client
            .agent_start(name, kind, args, pane_id, timing.ready)
            .await
        {
            Ok(_) => break,
            Err(CallError::Herdr(e))
                if e.code == "agent_pane_busy" && Instant::now() < shell_deadline =>
            {
                sleep(timing.poll).await;
            }
            Err(e) => return Err(e.into()),
        }
    }

    let started = Instant::now();
    let mut launched = false;
    loop {
        if let Some(outcome) = check(client, name, kind, pane_id).await? {
            return outcome;
        }
        if !launched {
            launched = has_foreground_program(client, pane_id).await?;
            if !launched && started.elapsed() >= timing.launch {
                return Err(StartError::NotLaunched { kind: kind.into() });
            }
        }
        if started.elapsed() >= timing.ready {
            return Err(StartError::TimedOut {
                kind: kind.into(),
                timeout: timing.ready,
            });
        }
        sleep(timing.poll).await;
    }
}

async fn check(
    client: &Client,
    name: &str,
    kind: &str,
    pane_id: &str,
) -> Result<Option<Result<Started, StartError>>, StartError> {
    let agent = match client.agent_get(name).await {
        Ok(agent) => agent,
        Err(CallError::Herdr(e)) if e.code == "agent_not_found" => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if agent.pane_id != pane_id {
        return Ok(None);
    }
    if let Some(actual) = agent.agent.as_deref().filter(|a| *a != kind) {
        return Ok(Some(Err(StartError::KindMismatch {
            expected: kind.into(),
            actual: actual.into(),
        })));
    }
    let ready = agent.interactive_ready == Some(true);
    let pending = agent.launch_pending == Some(true);
    Ok(match agent.agent_status {
        AgentStatus::Blocked => Some(Ok(Started::Blocked(agent))),
        AgentStatus::Idle | AgentStatus::Done if ready => Some(Ok(Started::Ready(agent))),
        // codex reports `unknown` while it waits for input (herdr's CLI special-cases it too).
        AgentStatus::Unknown if ready && kind == "codex" => Some(Ok(Started::Ready(agent))),
        AgentStatus::Idle | AgentStatus::Done if !pending => {
            Some(Err(StartError::Exited { kind: kind.into() }))
        }
        _ => None,
    })
}

async fn has_foreground_program(client: &Client, pane_id: &str) -> Result<bool, CallError> {
    let info = client.pane_process_info(pane_id).await?;
    Ok(info
        .foreground_processes
        .iter()
        .any(|p| Some(p.pid) != info.shell_pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_names() {
        for ok in [
            "claude",
            "claude-1a2b",
            "a",
            "a0",
            "x_y",
            "a_b-c",
            &"a".repeat(32),
        ] {
            assert!(is_valid_agent_name(ok), "{ok}");
        }
        for bad in [
            "",
            "A",
            "1a",
            "1abc",
            "Claude",
            "a b",
            "ab cd",
            "a.b",
            "a\u{00e9}",
            &"a".repeat(33),
        ] {
            assert!(!is_valid_agent_name(bad), "{bad}");
        }
        assert!(AGENT_KINDS.iter().all(|k| is_valid_agent_name(k)));
    }
}
