//! Keeps the [`Store`] in step with herdr-core.
//!
//! One subscription to every terminal gives a snapshot and then each fact change; a second one
//! follows the desktop app's layout document, which names spaces and tabs. A terminal is an
//! agent while its program reports a status, or while nanocode, which reports none, runs in it:
//! its status is read from its session's log every [`NANOCODE_POLL`]. When the core says the
//! bridge missed events, or a stream breaks, everything is rebuilt from a fresh subscription; when
//! the core is unreachable the loop retries with backoff, like the herdr sync.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use kelpie_herdr::hc::{
    self, Foreground, LAYOUT_DOC, Notification, Status, SubscribeParams, Terminal, TerminalEvent,
};
use kelpie_proto::{AgentStatus, HerdrStatus, SERVER_HERDR_CORE, SHELL};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    nanocode::{self, Reading, SessionFile},
    sessions_core,
    state::{Observed, PaneFacts, Store},
    sync::Backoff,
};

/// How often the logs of nanocode's sessions are read for their status.
const NANOCODE_POLL: Duration = Duration::from_secs(1);

/// Workspace of terminals the desktop app does not show (started with `hc run`, say).
pub(crate) const OTHER_WORKSPACE: &str = "hc";
const OTHER_WORKSPACE_NAME: &str = "Other terminals";

#[derive(Debug, thiserror::Error)]
enum SyncError {
    #[error(transparent)]
    Call(#[from] hc::CallError),
    #[error("herdr-core speaks protocol generation {0}; this bridge speaks {gen}", gen = hc::GENERATION)]
    Generation(u32),
    #[error("event stream ended: {0}")]
    Stream(#[from] hc::StreamError),
    #[error("herdr-core says events were missed")]
    Missed,
}

/// Runs until `shutdown` is cancelled.
pub(crate) async fn run(
    client: hc::Client,
    store: Arc<Store>,
    nanocode_home: Option<PathBuf>,
    shutdown: CancellationToken,
) {
    let mut backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(30));
    loop {
        let outcome = tokio::select! {
            () = shutdown.cancelled() => return,
            outcome = session(&client, &store, nanocode_home.as_ref()) => outcome,
        };
        let Err(error) = outcome;
        if matches!(error, SyncError::Missed) {
            tracing::info!(%error, "resynchronising with herdr-core");
            backoff.reset();
            continue;
        }
        tracing::warn!(%error, "herdr-core connection lost");
        store.set_herdr(HerdrStatus {
            connected: false,
            version: None,
            error: Some(error.to_string()),
            server: Some(SERVER_HERDR_CORE.into()),
        });
        let delay = backoff.next_delay();
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// One connected session; only returns on failure.
async fn session(
    client: &hc::Client,
    store: &Arc<Store>,
    nanocode_home: Option<&PathBuf>,
) -> Result<std::convert::Infallible, SyncError> {
    let hello = client.hello().await?;
    if hello.generation != hc::GENERATION {
        return Err(SyncError::Generation(hello.generation));
    }
    // Subscribe before reading, so nothing between the two is missed.
    let docs = SubscribeParams {
        docs: vec![LAYOUT_DOC.into()],
        ..SubscribeParams::default()
    };
    let (_, mut doc_events) = client.subscribe(&docs).await?;
    let layout = Layout::parse(&client.doc_get(LAYOUT_DOC).await?.value);
    let (snapshot, mut events) = client.subscribe(&SubscribeParams::default()).await?;

    let mut model = Model::new(layout, home());
    for terminal in snapshot.terminals {
        model.upsert(terminal);
    }
    // Before the panes are published, so they are found with their status.
    model.watch_nanocode(nanocode_home).await;
    let mut poll = tokio::time::interval(NANOCODE_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (workspaces, tabs) = model.names();
    store.replace_all(workspaces, tabs, model.observed_all());
    store.set_herdr(HerdrStatus {
        connected: true,
        version: Some(hello.version),
        error: None,
        server: Some(SERVER_HERDR_CORE.into()),
    });

    loop {
        tokio::select! {
            notification = doc_events.next() => match notification? {
                Notification::Event(_) => {
                    model.layout = Layout::parse(&client.doc_get(LAYOUT_DOC).await?.value);
                    let (workspaces, tabs) = model.names();
                    store.set_names(workspaces, tabs);
                }
                Notification::Heartbeat => {}
                Notification::Missed => return Err(SyncError::Missed),
            },
            notification = events.next() => match notification? {
                Notification::Event(event) => apply(client, store, &mut model, event).await?,
                Notification::Heartbeat => {}
                Notification::Missed => return Err(SyncError::Missed),
            },
            _ = poll.tick() => {
                for address in model.watch_nanocode(nanocode_home).await {
                    if let Some(observed) = model.observed(&address) {
                        store.observe(observed);
                    }
                }
            }
        }
    }
}

async fn apply(
    client: &hc::Client,
    store: &Store,
    model: &mut Model,
    event: TerminalEvent,
) -> Result<(), SyncError> {
    let Some(address) = event.terminal.clone() else {
        return Ok(());
    };
    match event.kind.as_str() {
        "status" => {
            let Some(terminal) = model.terminals.get_mut(&address) else {
                return Ok(());
            };
            terminal.status = serde_json::from_value::<Option<Status>>(
                event.data.get("status").cloned().unwrap_or(Value::Null),
            )
            .unwrap_or(None);
            model.remember_app(&address);
        }
        "finished" => {
            nanocode_leaving(store, model, &address, None).await;
            let Some(terminal) = model.terminals.get_mut(&address) else {
                return Ok(());
            };
            terminal.state = "finished".into();
            terminal.foreground = None;
        }
        // Only nanocode coming or going is shown.
        "foreground" => {
            let Ok(foreground) = serde_json::from_value::<Foreground>(event.data) else {
                return Ok(());
            };
            nanocode_leaving(store, model, &address, Some(&foreground)).await;
            let Some(terminal) = model.terminals.get_mut(&address) else {
                return Ok(());
            };
            let was = nanocode::process_in(terminal);
            terminal.foreground = Some(foreground);
            if nanocode::process_in(terminal) == was {
                return Ok(());
            }
            model.nanocode.remove(&address);
        }
        "removed" => {
            model.remove(&address);
            store.remove_pane(&address);
            return Ok(());
        }
        // Facts the bridge does not show.
        "turn" | "size" | "keep" => return Ok(()),
        "created" => match serde_json::from_value::<Terminal>(event.data) {
            Ok(terminal) => model.upsert(terminal),
            Err(_) => refetch(client, model, &address).await?,
        },
        // `labels`, `title`, `lost`, `restarted` and anything newer: take the whole terminal.
        _ => refetch(client, model, &address).await?,
    }
    let (workspaces, tabs) = model.names();
    store.set_names(workspaces, tabs);
    match model.observed(&address) {
        Some(observed) => store.observe(observed),
        None => store.remove_pane(&address),
    }
    Ok(())
}

async fn refetch(client: &hc::Client, model: &mut Model, address: &str) -> Result<(), SyncError> {
    match client.get(address).await {
        Ok(terminal) => model.upsert(terminal),
        Err(e) if e.kind() == Some("not_found") => model.remove(address),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn home() -> Option<String> {
    dirs::home_dir().map(|h| h.to_string_lossy().into_owned())
}

/// The desktop app's spaces and tabs, from its `herdr-app` document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    spaces: Vec<Space>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Space {
    id: String,
    /// Empty: nobody named it.
    name: String,
    folder: String,
    /// `(id, name)`, in order; an empty name means unnamed.
    tabs: Vec<(String, String)>,
}

impl Layout {
    /// Reads what it understands of the document; anything else is ignored.
    pub(crate) fn parse(doc: &Value) -> Self {
        let text =
            |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        let spaces = doc
            .get("spaces")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|space| {
                let id = text(space, "id");
                (!id.is_empty()).then(|| Space {
                    name: text(space, "name"),
                    folder: text(space, "folder"),
                    tabs: space
                        .get("tabs")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|tab| (text(tab, "id"), text(tab, "name")))
                        .filter(|(id, _)| !id.is_empty())
                        .collect(),
                    id,
                })
            })
            .collect();
        Self { spaces }
    }

    /// Whether the app has a space with this id.
    pub(crate) fn has_space(&self, id: &str) -> bool {
        self.spaces.iter().any(|s| s.id == id)
    }
}

/// A folder as the desktop app names an unnamed space: its last component, `~` at home.
fn folder_name(folder: &str, home: Option<&str>) -> String {
    if folder.is_empty() {
        return String::new();
    }
    if home == Some(folder) {
        return "~".into();
    }
    Path::new(folder)
        .file_name()
        .map_or_else(|| folder.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Kelpie's name for an agent herdr-core reports by its own name.
pub(crate) fn agent_kind(app: &str) -> String {
    match app {
        "claude-code" => "claude".into(),
        "cursor-agent" => "cursor".into(),
        other => other.to_owned(),
    }
}

fn map_status(state: &str) -> AgentStatus {
    match state {
        "working" => AgentStatus::Working,
        "blocked" => AgentStatus::Blocked,
        "done" => AgentStatus::Done,
        "idle" => AgentStatus::Idle,
        "error" => AgentStatus::Error,
        _ => AgentStatus::Unknown,
    }
}

/// What the bridge knows of the core's terminals, and how they map to Kelpie's panes.
#[derive(Debug)]
pub(crate) struct Model {
    terminals: HashMap<String, Terminal>,
    /// The last program each terminal's status named; a later record may leave it out.
    apps: HashMap<String, String>,
    /// The session of nanocode in each terminal where it runs and has one.
    nanocode: HashMap<String, Watched>,
    layout: Layout,
    home: Option<String>,
}

/// A session of nanocode, as read from its log.
#[derive(Debug)]
struct Watched {
    session: SessionFile,
    /// Where it stood when first read.
    baseline: Reading,
    status: AgentStatus,
}

/// Before nanocode leaves terminal `address` (for `next` in the foreground, or as the terminal
/// finishes): what its log says last, so that a turn that ended is not taken for one cut short.
async fn nanocode_leaving(
    store: &Store,
    model: &mut Model,
    address: &str,
    next: Option<&Foreground>,
) {
    if next.is_some_and(nanocode::is_nanocode) {
        return;
    }
    let Some(watched) = model.nanocode.get(address) else {
        return;
    };
    if watched.status != AgentStatus::Working {
        return;
    }
    let session = watched.session.clone();
    let Ok(Ok(reading)) = tokio::task::spawn_blocking(move || nanocode::read(&session)).await
    else {
        return;
    };
    let Some(watched) = model.nanocode.get_mut(address) else {
        return;
    };
    watched.status = nanocode::status(&reading, &watched.baseline);
    if watched.status != AgentStatus::Working
        && let Some(observed) = model.observed(address)
    {
        store.observe(observed);
    }
}

/// Where a terminal shows: workspace and tab ids.
struct Place {
    workspace: String,
    tab: String,
}

impl Model {
    pub(crate) fn new(layout: Layout, home: Option<String>) -> Self {
        Self {
            terminals: HashMap::new(),
            apps: HashMap::new(),
            nanocode: HashMap::new(),
            layout,
            home,
        }
    }

    pub(crate) fn upsert(&mut self, terminal: Terminal) {
        let address = terminal.address.clone();
        self.terminals.insert(address.clone(), terminal);
        self.remember_app(&address);
    }

    fn remember_app(&mut self, address: &str) {
        if let Some(app) = self
            .terminals
            .get(address)
            .and_then(|t| t.status.as_ref())
            .and_then(|s| s.app.clone())
        {
            self.apps.insert(address.to_owned(), app);
        }
    }

    pub(crate) fn remove(&mut self, address: &str) {
        self.terminals.remove(address);
        self.apps.remove(address);
        self.nanocode.remove(address);
    }

    /// Reads the session of each nanocode running (its home is `home`); answers the terminals
    /// whose status changed.
    async fn watch_nanocode(&mut self, home: Option<&PathBuf>) -> Vec<String> {
        let running: Vec<(String, u32)> = self
            .terminals
            .values()
            .filter_map(|t| Some((t.address.clone(), nanocode::process_in(t)?)))
            .collect();
        self.nanocode
            .retain(|address, _| running.iter().any(|(a, _)| a == address));
        let Some(home) = home.cloned().filter(|_| !running.is_empty()) else {
            return Vec::new();
        };
        let read = tokio::task::spawn_blocking(move || {
            running
                .into_iter()
                .map(|(address, pid)| {
                    let session = nanocode::session_of(&home, &[pid]);
                    let reading = session.as_ref().map(nanocode::read);
                    (address, session, reading)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut changed = Vec::new();
        for (address, session, reading) in read {
            let before = self.nanocode.get(&address).map(|w| w.status);
            match (session, reading) {
                (Some(session), Some(Ok(reading))) => {
                    let mut watched = match self.nanocode.remove(&address) {
                        Some(watched) if watched.session == session => watched,
                        _ => Watched {
                            session,
                            baseline: reading.clone(),
                            status: AgentStatus::Idle,
                        },
                    };
                    watched.status = nanocode::status(&reading, &watched.baseline);
                    self.nanocode.insert(address.clone(), watched);
                }
                (_, Some(Err(error))) => {
                    tracing::debug!(%error, terminal = %address, "nanocode's session not read");
                }
                _ => {
                    self.nanocode.remove(&address);
                }
            }
            if self.nanocode.get(&address).map(|w| w.status) != before {
                changed.push(address);
            }
        }
        changed
    }

    /// `machine/` for a connected machine's terminal, else empty: ids in labels are local to
    /// their machine.
    fn machine_prefix(address: &str) -> &str {
        address.rfind('/').map_or("", |i| &address[..=i])
    }

    fn place(&self, terminal: &Terminal) -> Place {
        let prefix = Self::machine_prefix(&terminal.address);
        let labels = |t: &Terminal| {
            Some((
                t.labels.get(hc::SPACE_LABEL)?.clone(),
                t.labels.get(hc::TAB_LABEL).cloned().unwrap_or_default(),
            ))
        };
        // A sub-agent belongs to its parent's tab.
        let mut found = labels(terminal);
        let mut parent = terminal.parent.clone();
        let mut seen = HashSet::new();
        while found.is_none()
            && let Some(p) = parent.take()
            && seen.insert(p.clone())
            && let Some(t) = self.terminals.get(&p)
        {
            found = labels(t);
            parent = t.parent.clone();
        }
        match found {
            Some((space, tab)) => Place {
                workspace: format!("{prefix}{space}"),
                tab: format!("{prefix}{tab}"),
            },
            None => Place {
                workspace: OTHER_WORKSPACE.into(),
                tab: terminal.address.clone(),
            },
        }
    }

    pub(crate) fn observed(&self, address: &str) -> Option<Observed> {
        let terminal = self.terminals.get(address)?;
        let place = self.place(terminal);
        let agent = terminal.status.as_ref().map(|s| {
            let app = s
                .app
                .as_deref()
                .or(self.apps.get(address).map(String::as_str));
            agent_kind(app.unwrap_or("agent"))
        });
        // nanocode reports nothing: until its session is read, it waits.
        let nanocode = nanocode::process_in(terminal).map(|_| {
            self.nanocode
                .get(address)
                .map_or(AgentStatus::Idle, |w| w.status)
        });
        let agent = agent.or_else(|| nanocode.map(|_| nanocode::AGENT.to_owned()));
        // A shell started from the app lists until it ends (as what runs in it, if an agent).
        let agent = agent.or_else(|| sessions_core::is_shell(terminal).then(|| SHELL.to_owned()));
        let status = match (&terminal.status, nanocode) {
            (Some(status), _) => map_status(&status.state),
            (None, Some(status)) => status,
            (None, None) => AgentStatus::Unknown,
        };
        let name = terminal
            .name
            .clone()
            .or_else(|| (!terminal.title.is_empty()).then(|| terminal.title.clone()));
        Some(Observed {
            facts: PaneFacts::new(
                terminal.address.clone(),
                terminal.address.clone(),
                place.workspace,
                place.tab,
                name,
                agent,
                status,
            ),
            ended: !terminal.is_live(),
        })
    }

    pub(crate) fn observed_all(&self) -> Vec<Observed> {
        self.terminals
            .keys()
            .filter_map(|a| self.observed(a))
            .collect()
    }

    /// Names of workspaces and tabs: the app's own names when set; else its `where` label of a
    /// terminal there (`Space / Tab`, the names the app shows); else the space's folder and the
    /// tab's position.
    pub(crate) fn names(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        let mut workspaces = HashMap::new();
        let mut tabs = HashMap::new();
        let mut addresses: Vec<&String> = self.terminals.keys().collect();
        addresses.sort();
        // From the `where` labels first, so the layout's names win below.
        for address in &addresses {
            let terminal = &self.terminals[*address];
            let place = self.place(terminal);
            if place.workspace == OTHER_WORKSPACE {
                workspaces.insert(place.workspace, OTHER_WORKSPACE_NAME.to_owned());
                let name = terminal
                    .name
                    .clone()
                    .unwrap_or_else(|| terminal.address.clone());
                tabs.insert(place.tab, name);
                continue;
            }
            if let Some((space, tab)) = terminal
                .labels
                .get("where")
                .and_then(|w| w.rsplit_once(" / "))
            {
                workspaces
                    .entry(place.workspace)
                    .or_insert_with(|| space.to_owned());
                tabs.entry(place.tab).or_insert_with(|| tab.to_owned());
            }
        }
        for space in &self.layout.spaces {
            if !space.name.is_empty() {
                workspaces.insert(space.id.clone(), space.name.clone());
            } else {
                let folder = folder_name(&space.folder, self.home.as_deref());
                workspaces.entry(space.id.clone()).or_insert(folder);
            }
            for (i, (id, name)) in space.tabs.iter().enumerate() {
                if !name.is_empty() {
                    tabs.insert(id.clone(), name.clone());
                } else {
                    tabs.entry(id.clone())
                        .or_insert_with(|| (i + 1).to_string());
                }
            }
        }
        (workspaces, tabs)
    }

    /// `(id, name)` of every space of the layout, in its order, named as [`Self::names`] does:
    /// as the app shows them. (A space's `folder` is where it was opened, not what it shows.)
    pub(crate) fn spaces(&self) -> Vec<(String, String)> {
        let (mut names, _) = self.names();
        self.layout
            .spaces
            .iter()
            .map(|s| (s.id.clone(), names.remove(&s.id).unwrap_or_default()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn terminal(value: Value) -> Terminal {
        serde_json::from_value(value).unwrap()
    }

    fn layout() -> Layout {
        Layout::parse(&json!({"spaces": [
            {"id": "sp1", "name": "", "folder": "/home/me/projects/Kelpie",
             "tabs": [{"id": "tb1", "name": ""}, {"id": "tb2", "name": "fix login"}]},
            {"id": "sp2", "name": "Docs", "folder": "/home/me", "tabs": [{"id": "tb3", "name": ""}]},
        ]}))
    }

    #[test]
    fn names_come_from_layout_then_where_then_folder() {
        let mut model = Model::new(layout(), Some("/home/me".into()));
        model.upsert(terminal(json!({"address": "t1", "state": "live",
            "labels": {"herdr.space": "sp1", "herdr.tab": "tb1", "where": "kelpie-repo / 1"}})));
        let (workspaces, tabs) = model.names();
        // Unnamed space: the app's `where` name (its repo) beats the folder.
        assert_eq!(workspaces["sp1"], "kelpie-repo");
        assert_eq!(workspaces["sp2"], "Docs");
        assert_eq!(tabs["tb1"], "1");
        assert_eq!(tabs["tb2"], "fix login");
        assert_eq!(tabs["tb3"], "1");

        let model = Model::new(layout(), Some("/home/me".into()));
        assert_eq!(model.names().0["sp1"], "Kelpie");
        assert_eq!(folder_name("/home/me", Some("/home/me")), "~");
    }

    #[test]
    fn spaces_are_named_as_the_app_shows_them() {
        // Two spaces opened in the same folder, which the app now shows by other names.
        let layout = Layout::parse(&json!({"spaces": [
            {"id": "sp1", "name": "", "folder": "/home/me/Grimoire", "tabs": [{"id": "tb1"}]},
            {"id": "sp2", "name": "", "folder": "/home/me/Grimoire", "tabs": [{"id": "tb2"}]},
            {"id": "sp3", "name": "Docs", "folder": "/home/me/Grimoire", "tabs": []},
            {"id": "sp4", "name": "", "folder": "/home/me/Kelpie", "tabs": []},
        ]}));
        let mut model = Model::new(layout, Some("/home/me".into()));
        model.upsert(terminal(json!({"address": "t1", "state": "live",
            "labels": {"herdr.space": "sp1", "herdr.tab": "tb1", "where": "crops / 1"}})));
        model.upsert(terminal(json!({"address": "t2", "state": "live",
            "labels": {"herdr.space": "sp2", "herdr.tab": "tb2", "where": "wstack / 1"}})));
        assert_eq!(
            model.spaces(),
            [
                ("sp1".to_owned(), "crops".to_owned()),
                ("sp2".into(), "wstack".into()),
                ("sp3".into(), "Docs".into()),
                ("sp4".into(), "Kelpie".into()),
            ]
        );
    }

    #[test]
    fn agents_are_terminals_reporting_a_status() {
        let mut model = Model::new(layout(), None);
        model.upsert(terminal(
            json!({"address": "t1", "state": "live", "title": "Fix it",
            "labels": {"herdr.space": "sp1", "herdr.tab": "tb1"},
            "status": {"app": "claude-code", "state": "blocked", "kind": "permission"}}),
        ));
        model.upsert(terminal(json!({"address": "t2", "state": "live",
            "labels": {"herdr.space": "sp1", "herdr.tab": "tb1"}})));
        let t1 = model.observed("t1").unwrap();
        let rendered = format!("{:?}", t1.facts);
        assert!(rendered.contains("agent: Some(\"claude\")"), "{rendered}");
        assert!(rendered.contains("status: Blocked"), "{rendered}");
        assert!(rendered.contains("name: Some(\"Fix it\")"), "{rendered}");
        assert!(format!("{:?}", model.observed("t2").unwrap().facts).contains("agent: None"));

        // A later record without `app` keeps the program it named before.
        model.terminals.get_mut("t1").unwrap().status = Some(Status {
            state: "idle".into(),
            ..Status::default()
        });
        assert!(format!("{:?}", model.observed("t1").unwrap().facts).contains("Some(\"claude\")"));
    }

    #[test]
    fn sub_agents_join_their_parents_tab_and_strays_go_elsewhere() {
        let mut model = Model::new(layout(), None);
        model.upsert(terminal(json!({"address": "t1", "state": "live",
            "labels": {"herdr.space": "sp1", "herdr.tab": "tb2"}})));
        model.upsert(terminal(
            json!({"address": "t5", "state": "live", "parent": "t1",
            "status": {"app": "codex", "state": "working"}}),
        ));
        model.upsert(terminal(json!({"address": "t6", "state": "live",
            "status": {"app": "pi", "state": "idle"}})));
        model.upsert(terminal(json!({"address": "box/t2", "state": "live",
            "labels": {"herdr.space": "sp9", "herdr.tab": "tb9", "where": "api / 2"},
            "status": {"app": "claude-code", "state": "idle"}})));
        let facts = |a: &str| format!("{:?}", model.observed(a).unwrap().facts);
        assert!(
            facts("t5").contains("workspace_id: \"sp1\", tab_id: \"tb2\""),
            "{}",
            facts("t5")
        );
        assert!(
            facts("t6").contains("workspace_id: \"hc\", tab_id: \"t6\""),
            "{}",
            facts("t6")
        );
        assert!(
            facts("box/t2").contains("workspace_id: \"box/sp9\""),
            "{}",
            facts("box/t2")
        );
        let (workspaces, tabs) = model.names();
        assert_eq!(workspaces["box/sp9"], "api");
        assert_eq!(tabs["box/tb9"], "2");
        assert_eq!(workspaces[OTHER_WORKSPACE], OTHER_WORKSPACE_NAME);
    }
}
