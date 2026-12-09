//! Starting agents from the app (`GET /v1/sessions/options`, `POST /v1/sessions`) and closing
//! them (`DELETE /v1/panes/{id}`).
//!
//! A session is a new herdr workspace (or a new tab in an existing one) whose shell starts one of
//! the agents herdr supports. The app can only pick from that fixed list, never a command line.
//! Closing removes the agent's pane, and with it its tab or workspace when nothing else is there.
//! On herdr-core the same happens in the desktop app's spaces and tabs (see [`crate::sessions_core`]).
//!
//! Agents that take a model on their command line can be started with another one than their
//! default ([`crate::models`]); the options suggest models for each. Hermes can also be started
//! with one of its profiles.
//!
//! A session can also be a plain shell ([`SHELL`]): the new pane's shell, left as it is. The app
//! lists it (and can close it) like an agent until it ends. The form offers only the agents whose
//! command the user's shell finds.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kelpie_herdr::{
    CallError, Client, Created, hc,
    launch::{self, AGENT_KINDS, StartError, Started, Timing},
};
use kelpie_proto::{
    MAX_INPUT_TEXT, NewSession, SHELL, SessionOptions, SessionStarted, WorkspaceRef,
};
use rand::RngExt;

use crate::{
    backend::{Backend, BackendError},
    config::SessionsConfig,
    models,
    sessions_core::{self, CHECK_WITHIN, CORE_AGENTS, is_posix_shell, shell_flags, user_shell},
    state::Store,
};

pub(crate) const MAX_DIRECTORIES: usize = 12;

/// How long the agents found installed are trusted before looking again.
const INSTALLED_FOR: Duration = Duration::from_secs(60);

/// Which agents the app may start; none means sessions are off.
#[derive(Debug, Clone)]
pub struct SessionPolicy {
    /// `None`: every agent the backend can start, and a plain shell.
    agents: Option<Vec<String>>,
    timing: Timing,
    /// Agents taken as installed without looking (tests); `None`: ask the user's shell.
    installed: Option<Vec<String>>,
    /// What the user's shell last found, and when.
    found: Arc<Mutex<Option<Found>>>,
    /// Where the shells started on herdr are kept across restarts; `None`: in memory only.
    shells_file: Option<PathBuf>,
    /// Where the agents' own settings (their models) are read.
    settings: models::Settings,
}

/// Agents found installed, and when.
type Found = (Instant, Vec<String>);

impl Default for SessionPolicy {
    /// Every agent the backend can start, and a plain shell.
    fn default() -> Self {
        Self {
            agents: None,
            timing: Timing::default(),
            installed: None,
            found: Arc::default(),
            shells_file: None,
            settings: models::Settings::default(),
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

    /// The same policy, keeping the shells started on herdr in `file` across restarts.
    pub fn with_shells_file(self, file: PathBuf) -> Self {
        Self {
            shells_file: Some(file),
            ..self
        }
    }

    /// The same policy, reading the agents' settings under `home` instead of the user's.
    pub fn with_agent_settings(self, home: impl Into<PathBuf>) -> Self {
        Self {
            settings: models::Settings::under(home),
            ..self
        }
    }

    pub(crate) fn shells_file(&self) -> Option<&Path> {
        self.shells_file.as_deref()
    }

    /// The same policy, taking exactly `agents` as installed instead of asking the user's shell
    /// (tests: what is installed where they run does not matter).
    pub fn with_installed<S: Into<String>>(self, agents: impl IntoIterator<Item = S>) -> Self {
        Self {
            installed: Some(agents.into_iter().map(Into::into).collect()),
            ..self
        }
    }

    pub fn enabled(&self) -> bool {
        self.agents.as_ref().is_none_or(|a| !a.is_empty())
    }

    /// The agents the app may start on `backend` (and [`SHELL`] when it may start a shell),
    /// installed or not.
    pub(crate) fn agents(&self, backend: &Backend) -> Vec<String> {
        let mut supported: Vec<&str> = match backend {
            Backend::Herdr(_) => AGENT_KINDS.to_vec(),
            Backend::Core(_) => CORE_AGENTS.iter().map(|(name, _)| *name).collect(),
        };
        supported.push(SHELL);
        match &self.agents {
            Some(agents) => agents
                .iter()
                .filter(|a| supported.contains(&a.as_str()))
                .cloned()
                .collect(),
            None => supported.into_iter().map(str::to_owned).collect(),
        }
    }

    /// Of `agents`, the shell and the agents whose command the user's shell finds. When it
    /// cannot tell, all of them.
    async fn installed(&self, backend: &Backend, agents: Vec<String>) -> Vec<String> {
        let found = match &self.installed {
            Some(fixed) => fixed.clone(),
            None => match self.found_lately() {
                Some(found) => found,
                None => {
                    let programs: Vec<String> =
                        agents.iter().filter(|a| *a != SHELL).cloned().collect();
                    let found = match backend {
                        // herdr runs an agent kind as the program of that name.
                        Backend::Herdr(_) => found_locally(&programs).await,
                        Backend::Core(core) => sessions_core::installed(core, &programs).await,
                    };
                    let Some(found) = found else {
                        return agents;
                    };
                    *self.found.lock().expect("poisoned") = Some((Instant::now(), found.clone()));
                    found
                }
            },
        };
        agents
            .into_iter()
            .filter(|a| a == SHELL || found.contains(a))
            .collect()
    }

    fn found_lately(&self) -> Option<Vec<String>> {
        let found = self.found.lock().expect("poisoned");
        found
            .as_ref()
            .filter(|(at, _)| at.elapsed() < INSTALLED_FOR)
            .map(|(_, agents)| agents.clone())
    }

    /// Looks again next time (an agent turned out not to be installed).
    fn forget_found(&self) {
        *self.found.lock().expect("poisoned") = None;
    }
}

/// Printed before each program the user's shell finds.
const FOUND_MARK: &str = "kelpie-found:";

/// Of `programs`, those the user's shell finds (as a herdr pane's shell would); `None` when the
/// shell did not answer.
async fn found_locally(programs: &[String]) -> Option<Vec<String>> {
    if programs.is_empty() {
        return Some(Vec::new());
    }
    let shell = user_shell();
    let (shell, flags) = if is_posix_shell(&shell) {
        (shell, shell_flags().0)
    } else {
        ("/bin/sh".to_owned(), "-c")
    };
    let script = format!(
        r#"for p; do command -v "$p" >/dev/null 2>&1 && printf '{FOUND_MARK}%s\n' "$p"; done"#
    );
    let run = tokio::process::Command::new(&shell)
        .arg(flags)
        .arg(script)
        .arg(&shell)
        .args(programs)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = match tokio::time::timeout(CHECK_WITHIN, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not ask the shell which agents are installed");
            return None;
        }
        Err(_) => {
            tracing::warn!("the shell took too long to say which agents are installed");
            return None;
        }
    };
    // An interactive shell may print more (a greeting); only the marked lines count.
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().strip_prefix(FOUND_MARK))
            .filter(|p| programs.iter().any(|q| q == p))
            .map(str::to_owned)
            .collect(),
    )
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
    #[error("{0}")]
    BadModel(String),
    #[error("{0}")]
    BadProfile(String),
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
    let agents = policy.installed(backend, policy.agents(backend)).await;
    let mut options = match backend {
        Backend::Herdr(herdr) => herdr_options(herdr, agents).await,
        Backend::Core(core) => sessions_core::options(core, agents).await,
    }?;
    let settings = policy.settings.clone();
    let agents = options.agents.clone();
    (options.models, options.profiles) = tokio::task::spawn_blocking(move || {
        let models = agents
            .iter()
            .filter(|agent| models::flag(agent).is_some())
            .map(|agent| (agent.clone(), settings.suggestions(agent)))
            .collect();
        let profiles = agents
            .iter()
            .map(|agent| (agent.clone(), settings.profiles(agent)))
            .filter(|(_, profiles)| !profiles.is_empty())
            .collect();
        (models, profiles)
    })
    .await
    .unwrap_or_default();
    Ok(options)
}

/// The arguments that start `agent` with `profile` and `model`. On herdr they are typed into a
/// shell, so the model's name must not need quoting there (a profile is one of those listed,
/// whose names never do).
async fn launch_args(
    backend: &Backend,
    policy: &SessionPolicy,
    agent: &str,
    profile: Option<&str>,
    model: Option<&str>,
) -> Result<Vec<String>, SessionError> {
    let mut args = Vec::new();
    if let Some(profile) = profile.filter(|p| !p.is_empty()) {
        let settings = policy.settings.clone();
        let owned = agent.to_owned();
        let profiles = tokio::task::spawn_blocking(move || settings.profiles(&owned))
            .await
            .unwrap_or_default();
        let flag = models::profile_flag(agent)
            .filter(|_| profiles.iter().any(|p| p == profile))
            .ok_or_else(|| {
                SessionError::BadProfile(format!("{agent} has no profile {profile:?} on this host"))
            })?;
        args.extend([flag.to_owned(), profile.to_owned()]);
    }
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(args);
    };
    let flag = models::flag(agent)
        .ok_or_else(|| SessionError::BadModel(format!("{agent} cannot be given a model")))?;
    if !models::is_valid(model, matches!(backend, Backend::Core(_))) {
        return Err(SessionError::BadModel(format!(
            "{model:?} is not a model name this host can pass on"
        )));
    }
    args.extend([flag.to_owned(), model.to_owned()]);
    Ok(args)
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
        models: BTreeMap::new(),
        profiles: BTreeMap::new(),
    })
}

/// Creates the workspace or tab, starts the agent and sends the first prompt when it is ready.
/// A plain shell ([`SHELL`]) is the new pane's shell, marked in `store` (on herdr) to list it.
pub(crate) async fn start(
    backend: &Backend,
    policy: &SessionPolicy,
    store: &Store,
    request: NewSession,
) -> Result<SessionStarted, SessionError> {
    if !policy.enabled() {
        return Err(SessionError::Disabled);
    }
    if !policy.agents(backend).contains(&request.agent) {
        return Err(SessionError::AgentNotAllowed(request.agent));
    }
    if request.agent == SHELL {
        let cwd = resolve_directory(&request.cwd, &home_dir())?;
        return start_shell(backend, store, &cwd, request.workspace_id.as_deref()).await;
    }
    let prompt = request.prompt.clone().filter(|p| !p.trim().is_empty());
    if prompt.as_ref().is_some_and(|p| p.len() > MAX_INPUT_TEXT) {
        return Err(SessionError::PromptTooLong);
    }
    let args = launch_args(
        backend,
        policy,
        &request.agent,
        request.profile.as_deref(),
        request.model.as_deref(),
    )
    .await?;
    let cwd = resolve_directory(&request.cwd, &home_dir())?;
    let cwd_text = cwd.to_string_lossy().into_owned();
    let herdr = match backend {
        Backend::Herdr(herdr) => herdr,
        Backend::Core(core) => {
            let started = sessions_core::start(
                core,
                &request.agent,
                &args,
                &cwd_text,
                request.workspace_id.as_deref(),
                prompt.as_deref(),
                policy.timing.ready,
            )
            .await;
            if matches!(started, Err(SessionError::NotInstalled(_))) {
                policy.forget_found();
            }
            return started;
        }
    };

    let created = create(herdr, &cwd, request.workspace_id.as_deref(), &request.agent).await?;

    let name = format!("{}-{:04x}", request.agent, rand::rng().random::<u16>());
    let started = match launch::start_with_args(
        herdr,
        &name,
        &request.agent,
        &args,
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
            if matches!(e, StartError::NotLaunched { .. }) {
                policy.forget_found();
            }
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

/// A new tab in `workspace` (labelled `label`), or a new workspace named after `cwd`.
async fn create(
    herdr: &Client,
    cwd: &Path,
    workspace: Option<&str>,
    label: &str,
) -> Result<Created, SessionError> {
    let cwd_text = cwd.to_string_lossy();
    Ok(match workspace {
        Some(workspace) => herdr
            .tab_create(workspace, &cwd_text, label)
            .await
            .map_err(|e| match e {
                CallError::Herdr(h) if h.code == "workspace_not_found" => SessionError::NoWorkspace,
                e => e.into(),
            })?,
        None => herdr.workspace_create(&cwd_text, &label_for(cwd)).await?,
    })
}

async fn start_shell(
    backend: &Backend,
    store: &Store,
    cwd: &Path,
    workspace: Option<&str>,
) -> Result<SessionStarted, SessionError> {
    let herdr = match backend {
        Backend::Herdr(herdr) => herdr,
        Backend::Core(core) => {
            return sessions_core::start_shell(core, &cwd.to_string_lossy(), workspace).await;
        }
    };
    let created = create(herdr, cwd, workspace, SHELL).await?;
    store.mark_shell(&created.pane_id);
    tracing::info!(pane = %created.pane_id, "shell started");
    Ok(SessionStarted {
        pane_id: created.pane_id,
        workspace_id: created.workspace_id,
        ready: true,
        prompted: false,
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
/// else, so a session started from the app leaves nothing behind. Panes without an agent are
/// refused, unless they are shells started from the app.
pub(crate) async fn close(
    backend: &Backend,
    store: &Store,
    pane_id: &str,
) -> Result<Closed, SessionError> {
    let herdr = match backend {
        Backend::Herdr(herdr) => herdr,
        Backend::Core(core) => return sessions_core::close(core, pane_id).await,
    };
    let panes = herdr.pane_list().await?;
    let pane = panes
        .iter()
        .find(|p| p.pane_id == pane_id)
        .ok_or(SessionError::NoPane)?;
    if pane.agent.is_none() && !store.is_shell(pane_id) {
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
        let mut all: Vec<&str> = AGENT_KINDS.to_vec();
        all.push(SHELL);
        assert_eq!(SessionPolicy::from_config(&config).agents(&herdr), all);
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&core).len(),
            CORE_AGENTS.len() + 1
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
        // A shell only when listed.
        config.agents = Some(vec!["claude".into(), "shell".into()]);
        assert_eq!(
            SessionPolicy::from_config(&config).agents(&core),
            ["claude", "shell"]
        );
        config.enabled = false;
        assert!(!SessionPolicy::from_config(&config).enabled());
    }

    #[tokio::test]
    async fn the_users_shell_says_which_programs_are_installed() {
        let found = found_locally(&["sh".into(), "kelpie-no-such-program".into()]).await;
        assert_eq!(found.unwrap(), ["sh"]);
        assert_eq!(found_locally(&[]).await.unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn only_installed_agents_are_offered_and_the_shell_always() {
        let herdr = Backend::Herdr(Client::new("/nowhere"));
        let policy = SessionPolicy::default().with_installed(["codex"]);
        let agents = vec!["claude".into(), "codex".into(), SHELL.into()];
        assert_eq!(policy.installed(&herdr, agents).await, ["codex", SHELL]);
    }
}
