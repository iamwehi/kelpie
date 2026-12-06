//! Starting agents from the app (`GET /v1/sessions/options`, `POST /v1/sessions`) and closing
//! them (`DELETE /v1/panes/{id}`).
//!
//! A session is a new herdr workspace (or a new tab in an existing one) whose shell starts one of
//! the agents herdr supports. The app can only pick from that fixed list, never a command line.
//! Closing removes the agent's pane, and with it its tab or workspace when nothing else is there.
//! On herdr-core the same happens in the desktop app's spaces and tabs (see [`crate::sessions_core`]).

use std::path::{Path, PathBuf};

use kelpie_herdr::{
    CallError, Client, Created, hc,
    launch::{self, AGENT_KINDS, StartError, Started, Timing},
};
use kelpie_proto::{MAX_INPUT_TEXT, NewSession, SessionOptions, SessionStarted, WorkspaceRef};
use rand::RngExt;

use crate::{
    backend::{Backend, BackendError},
    config::SessionsConfig,
    sessions_core::{self, CORE_AGENTS},
};

pub(crate) const MAX_DIRECTORIES: usize = 12;

/// Which agents the app may start; none means sessions are off.
#[derive(Debug, Clone)]
pub struct SessionPolicy {
    /// `None`: every agent the backend can start.
    agents: Option<Vec<String>>,
    timing: Timing,
}

impl Default for SessionPolicy {
    /// Every agent the backend can start.
    fn default() -> Self {
        Self {
            agents: None,
            timing: Timing::default(),
        }
    }
}

impl SessionPolicy {
    pub fn from_config(config: &SessionsConfig) -> Self {
        match (config.enabled, &config.agents) {
            (false, _) => Self::disabled(),
            (true, agents) => Self {
                agents: agents.clone(),
                ..Self::default()
            },
        }
    }

    pub fn disabled() -> Self {
        Self {
            agents: Some(Vec::new()),
            ..Self::default()
        }
    }

    /// The same policy with other deadlines for starting agents (tests use short ones).
    pub fn with_timing(self, timing: Timing) -> Self {
        Self { timing, ..self }
    }

    pub fn enabled(&self) -> bool {
        self.agents.as_ref().is_none_or(|a| !a.is_empty())
    }

    /// The agents the app may start on `backend`.
    pub(crate) fn agents(&self, backend: &Backend) -> Vec<String> {
        let supported: Vec<&str> = match backend {
            Backend::Herdr(_) => AGENT_KINDS.to_vec(),
            Backend::Core(_) => CORE_AGENTS.iter().map(|(name, _)| *name).collect(),
        };
        match &self.agents {
            Some(agents) => agents
                .iter()
                .filter(|a| supported.contains(&a.as_str()))
                .cloned()
                .collect(),
            None => supported.into_iter().map(str::to_owned).collect(),
        }
    }
}

/// Why a session could not be started.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    #[error("starting agents from the app is turned off on this host")]
    Disabled,
    #[error("this host does not allow starting {0:?}")]
    AgentNotAllowed(String),
    #[error("{0}")]
    BadDirectory(String),
    #[error("the first prompt is limited to {MAX_INPUT_TEXT} bytes")]
    PromptTooLong,
    #[error("no such workspace")]
    NoWorkspace,
    #[error("no such pane")]
    NoPane,
    #[error("only panes running an agent can be closed from the app")]
    NotAnAgent,
    #[error("{0} is not installed on this host")]
    NotInstalled(String),
    #[error(transparent)]
    Start(StartError),
    #[error(transparent)]
    Backend(#[from] BackendError),
}

impl From<CallError> for SessionError {
    fn from(e: CallError) -> Self {
        Self::Backend(e.into())
    }
}

impl From<hc::CallError> for SessionError {
    fn from(e: hc::CallError) -> Self {
        Self::Backend(e.into())
    }
}

/// Suggestions for the "new session" form.
pub(crate) async fn options(
    backend: &Backend,
    policy: &SessionPolicy,
) -> Result<SessionOptions, SessionError> {
    if !policy.enabled() {
        return Err(SessionError::Disabled);
    }
    let agents = policy.agents(backend);
    match backend {
        Backend::Herdr(herdr) => herdr_options(herdr, agents).await,
        Backend::Core(core) => sessions_core::options(core, agents).await,
    }
}

async fn herdr_options(
    herdr: &Client,
    agents: Vec<String>,
) -> Result<SessionOptions, SessionError> {
    let home = home_dir();
    let panes = herdr.pane_list().await?;
    let mut directories: Vec<String> = Vec::new();
    // Later panes are newer; suggest their directories first.
    for pane in panes.iter().rev() {
        if let Some(dir) = pane.foreground_cwd.as_ref().or(pane.cwd.as_ref())
            && !directories.contains(dir)
        {
            directories.push(dir.clone());
        }
    }
    directories.truncate(MAX_DIRECTORIES - 1);
    let home_text = home.to_string_lossy().into_owned();
    if !directories.contains(&home_text) {
        directories.push(home_text.clone());
    }
    let workspaces = herdr
        .workspace_list()
        .await?
        .into_iter()
        .map(|w| WorkspaceRef {
            label: w.label.clone(),
            workspace_id: w.workspace_id,
        })
        .collect();
    Ok(SessionOptions {
        agents,
        directories,
        home: home_text,
        workspaces,
    })
}

/// Creates the workspace or tab, starts the agent and sends the first prompt when it is ready.
pub(crate) async fn start(
    backend: &Backend,
    policy: &SessionPolicy,
    request: NewSession,
) -> Result<SessionStarted, SessionError> {
    if !policy.enabled() {
        return Err(SessionError::Disabled);
    }
    if !policy.agents(backend).contains(&request.agent) {
        return Err(SessionError::AgentNotAllowed(request.agent));
    }
    let prompt = request.prompt.clone().filter(|p| !p.trim().is_empty());
    if prompt.as_ref().is_some_and(|p| p.len() > MAX_INPUT_TEXT) {
        return Err(SessionError::PromptTooLong);
    }
    let cwd = resolve_directory(&request.cwd, &home_dir())?;
    let cwd_text = cwd.to_string_lossy().into_owned();
    let herdr = match backend {
        Backend::Herdr(herdr) => herdr,
        Backend::Core(core) => {
            return sessions_core::start(
                core,
                &request.agent,
                &cwd_text,
                request.workspace_id.as_deref(),
                prompt.as_deref(),
                policy.timing.ready,
            )
            .await;
        }
    };

    let created = match &request.workspace_id {
        Some(workspace) => herdr
            .tab_create(workspace, &cwd_text, &request.agent)
            .await
            .map_err(|e| match e {
                CallError::Herdr(h) if h.code == "workspace_not_found" => SessionError::NoWorkspace,
                e => e.into(),
            })?,
        None => herdr.workspace_create(&cwd_text, &label_for(&cwd)).await?,
    };

    let name = format!("{}-{:04x}", request.agent, rand::rng().random::<u16>());
    let started = match launch::start(
        herdr,
        &name,
        &request.agent,
        &created.pane_id,
        policy.timing,
    )
    .await
    {
        Ok(started) => Some(started),
        // Slow to start: leave it running; the app shows it as it comes up.
        Err(StartError::TimedOut { .. }) => None,
        Err(e) => {
            discard(herdr, request.workspace_id.is_some(), &created).await;
            return Err(SessionError::Start(e));
        }
    };
    let ready = matches!(started, Some(Started::Ready(_)));
    let mut prompted = false;
    if let (true, Some(text)) = (ready, &prompt) {
        match herdr.agent_prompt(&name, text).await {
            Ok(()) => prompted = true,
            Err(error) => tracing::warn!(%error, pane = %created.pane_id, "first prompt not sent"),
        }
    }
    // Never log the directory or the prompt.
    tracing::info!(agent = %request.agent, pane = %created.pane_id, ready, prompted, "session started");
    Ok(SessionStarted {
        pane_id: created.pane_id,
        workspace_id: created.workspace_id,
        ready,
        prompted,
    })
}

/// What closing an agent's pane removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Closed {
    /// Other panes share its tab.
    Pane,
    /// Its tab held only this pane; other tabs remain in the workspace.
    Tab(String),
    /// The workspace held only this pane.
    Workspace(String),
}

/// Closes the agent in `pane_id`: its pane, or the smallest tab or workspace holding nothing
/// else, so a session started from the app leaves nothing behind. Panes without an agent (plain
/// shells) are refused.
pub(crate) async fn close(backend: &Backend, pane_id: &str) -> Result<Closed, SessionError> {
    let herdr = match backend {
        Backend::Herdr(herdr) => herdr,
        Backend::Core(core) => return sessions_core::close(core, pane_id).await,
    };
    let panes = herdr.pane_list().await?;
    let pane = panes
        .iter()
        .find(|p| p.pane_id == pane_id)
        .ok_or(SessionError::NoPane)?;
    if pane.agent.is_none() {
        return Err(SessionError::NotAnAgent);
    }
    let others = panes.iter().filter(|p| p.pane_id != pane_id);
    let closed = if others.clone().any(|p| p.tab_id == pane.tab_id) {
        Closed::Pane
    } else if others.clone().any(|p| p.workspace_id == pane.workspace_id) {
        Closed::Tab(pane.tab_id.clone())
    } else {
        Closed::Workspace(pane.workspace_id.clone())
    };
    let result = match &closed {
        Closed::Pane => herdr.pane_close(pane_id).await,
        Closed::Tab(tab) => herdr.tab_close(tab).await,
        Closed::Workspace(workspace) => herdr.workspace_close(workspace).await,
    };
    result.map_err(|e| match e {
        CallError::Herdr(h) if h.code.ends_with("_not_found") => SessionError::NoPane,
        e => e.into(),
    })?;
    tracing::info!(pane = %pane_id, ?closed, "session closed");
    Ok(closed)
}

async fn discard(herdr: &Client, in_existing_workspace: bool, created: &Created) {
    let closed = if in_existing_workspace {
        herdr.tab_close(&created.tab_id).await
    } else {
        herdr.workspace_close(&created.workspace_id).await
    };
    if let Err(error) = closed {
        tracing::warn!(%error, "could not close the workspace of a failed session");
    }
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// `~`, `~/x` or an absolute path, which must be an existing directory.
fn resolve_directory(text: &str, home: &Path) -> Result<PathBuf, SessionError> {
    let text = text.trim();
    let path = if text == "~" {
        home.to_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(text)
    };
    if !path.is_absolute() {
        return Err(SessionError::BadDirectory(format!(
            "{text:?} is not an absolute path"
        )));
    }
    match std::fs::metadata(&path) {
        Ok(m) if m.is_dir() => Ok(path),
        Ok(_) => Err(SessionError::BadDirectory(format!(
            "{text} is not a directory"
        ))),
        Err(_) => Err(SessionError::BadDirectory(format!("{text} does not exist"))),
    }
}

fn label_for(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_resolve_against_home() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("proj")).unwrap();
        std::fs::write(home.path().join("file"), "").unwrap();
        assert_eq!(resolve_directory("~", home.path()).unwrap(), home.path());
        assert_eq!(
            resolve_directory(" ~/proj ", home.path()).unwrap(),
            home.path().join("proj")
        );
        for bad in ["proj", "~/missing", "~/file", "~other/x"] {
            assert!(resolve_directory(bad, home.path()).is_err(), "{bad}");
        }
        assert_eq!(label_for(&home.path().join("proj")), "proj");
        assert_eq!(label_for(Path::new("/")), "/");
    }

    #[test]
    fn absolute_directory_resolves_and_empty_does_not() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("proj");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(
            resolve_directory(dir.to_str().unwrap(), home.path()).unwrap(),
            dir
        );
        assert!(resolve_directory("", home.path()).is_err());
    }

    #[test]
    fn policy_from_config() {
        let herdr = Backend::Herdr(Client::new("/nowhere"));
        let core = Backend::Core(hc::Client::new("/nowhere"));
        let mut config = SessionsConfig::default();
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&herdr),
            AGENT_KINDS
        );
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&core).len(),
            CORE_AGENTS.len()
        );
        config.agents = Some(vec!["claude".into(), "letta".into()]);
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&herdr),
            ["claude", "letta"]
        );
        // herdr-core cannot start letta.
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&core),
            ["claude"]
        );
        config.enabled = false;
        assert!(!SessionPolicy::from_config(&config).enabled());
    }
}
