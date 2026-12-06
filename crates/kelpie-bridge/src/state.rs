//! The bridge's model of herdr's session, and the change events derived from it.
//!
//! herdr facts (snapshot, lifecycle events, per-pane status events) are applied to a pane table.
//! After every mutation the table is rendered into the agent list clients see, diffed against what
//! was last published, and each difference is appended to the [`EventLog`].

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use kelpie_herdr::generated::{event, subscription_event, success_response};
use kelpie_proto::{Agent, AgentList, AgentRemoved, AgentStatus, Event, HerdrStatus, SHELL};

use crate::{
    events::{EventLog, Subscription},
    shells::ShellMarks,
};

/// Wall clock in Unix milliseconds (injectable for tests).
pub(crate) type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub(crate) fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    })
}

/// Facts about one pane, normalised from the several `PaneInfo` shapes herdr sends.
#[derive(Debug, Clone)]
pub(crate) struct PaneFacts {
    pane_id: String,
    terminal_id: String,
    workspace_id: String,
    tab_id: String,
    name: Option<String>,
    agent: Option<String>,
    status: AgentStatus,
}

macro_rules! pane_facts_from {
    ($t:ty) => {
        impl From<$t> for PaneFacts {
            fn from(p: $t) -> Self {
                Self {
                    status: map_status(&p.agent_status.to_string()),
                    agent: p.display_agent.or(p.agent),
                    name: p.label.or(p.title),
                    pane_id: p.pane_id,
                    terminal_id: p.terminal_id,
                    workspace_id: p.workspace_id,
                    tab_id: p.tab_id,
                }
            }
        }
    };
}
pane_facts_from!(success_response::PaneInfo);
pane_facts_from!(event::PaneInfo);

impl PaneFacts {
    /// Facts from a backend other than herdr's own shapes.
    pub(crate) fn new(
        pane_id: String,
        terminal_id: String,
        workspace_id: String,
        tab_id: String,
        name: Option<String>,
        agent: Option<String>,
        status: AgentStatus,
    ) -> Self {
        Self {
            pane_id,
            terminal_id,
            workspace_id,
            tab_id,
            name,
            agent,
            status,
        }
    }
}

/// A pane as a backend reports it in one snapshot or change (herdr-core).
#[derive(Debug, Clone)]
pub(crate) struct Observed {
    pub(crate) facts: PaneFacts,
    /// Its program has finished.
    pub(crate) ended: bool,
}

/// Maps a herdr status name to Kelpie's. herdr has no `error`; unknown names become `Unknown`.
fn map_status(herdr: &str) -> AgentStatus {
    match herdr {
        "working" => AgentStatus::Working,
        "blocked" => AgentStatus::Blocked,
        "done" => AgentStatus::Done,
        "idle" => AgentStatus::Idle,
        _ => AgentStatus::Unknown,
    }
}

fn is_active(status: AgentStatus) -> bool {
    matches!(status, AgentStatus::Working | AgentStatus::Blocked)
}

#[derive(Debug, Clone)]
struct PaneRecord {
    facts: PaneFacts,
    /// Sticky derived error: the agent went away while working or blocked (Proposal B).
    errored: bool,
    /// Agent name kept for display after the agent was released with an error.
    last_agent: Option<String>,
    status_since_ms: u64,
}

impl PaneRecord {
    fn effective_status(&self) -> AgentStatus {
        if self.errored {
            AgentStatus::Error
        } else {
            self.facts.status
        }
    }

    fn is_agent(&self) -> bool {
        self.facts.agent.is_some() || self.errored
    }
}

#[derive(Debug)]
struct Inner {
    workspaces: HashMap<String, String>,
    tabs: HashMap<String, String>,
    panes: HashMap<String, PaneRecord>,
    herdr: HerdrStatus,
    published: HashMap<String, Agent>,
    /// Plain shells started from the app on herdr, listed as agents of kind [`SHELL`].
    shells: ShellMarks,
    log: EventLog,
}

pub(crate) struct Store {
    inner: Mutex<Inner>,
    clock: Clock,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    pub(crate) fn new(event_capacity: usize, clock: Clock) -> Self {
        Self {
            inner: Mutex::new(Inner {
                workspaces: HashMap::new(),
                tabs: HashMap::new(),
                panes: HashMap::new(),
                herdr: HerdrStatus {
                    connected: false,
                    version: None,
                    error: Some("connecting".into()),
                    server: None,
                },
                published: HashMap::new(),
                shells: ShellMarks::default(),
                log: EventLog::new(event_capacity),
            }),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("bridge state poisoned")
    }

    /// Current agent list and the cursor it corresponds to.
    pub(crate) fn agents(&self) -> AgentList {
        let inner = self.lock();
        let mut agents: Vec<Agent> = inner.published.values().cloned().collect();
        agents.sort_by(|a, b| {
            (a.status.priority(), a.status_since_ms, &a.pane_id).cmp(&(
                b.status.priority(),
                b.status_since_ms,
                &b.pane_id,
            ))
        });
        AgentList {
            agents,
            cursor: inner.log.cursor(),
        }
    }

    /// One agent as clients see it now.
    pub(crate) fn agent(&self, pane_id: &str) -> Option<Agent> {
        self.lock().published.get(pane_id).cloned()
    }

    pub(crate) fn herdr(&self) -> HerdrStatus {
        self.lock().herdr.clone()
    }

    /// Subscribes to events after `last_event_id` (or from now).
    pub(crate) fn subscribe(&self, last_event_id: Option<&str>) -> Subscription {
        self.lock().log.subscribe(last_event_id)
    }

    pub(crate) fn set_herdr(&self, status: HerdrStatus) {
        let mut inner = self.lock();
        if inner.herdr != status {
            inner.herdr = status.clone();
            inner.log.push(Event::Herdr(status));
        }
    }

    /// Panes whose agent status must be watched (they currently host an agent).
    pub(crate) fn watched_panes(&self) -> HashSet<String> {
        self.lock()
            .panes
            .values()
            .filter(|p| p.facts.agent.is_some())
            .map(|p| p.facts.pane_id.clone())
            .collect()
    }

    /// Keeps the shells started from the app in `file`, so they are still listed after a
    /// restart; reads the ones kept there now.
    pub(crate) fn keep_shells_in(&self, file: PathBuf) {
        self.lock().shells = ShellMarks::in_file(file);
    }

    /// Lists the plain shell in `pane_id`, started from the app, as an agent of kind [`SHELL`]
    /// until its pane goes (the pane may not be known yet).
    pub(crate) fn mark_shell(&self, pane_id: &str) {
        let mut inner = self.lock();
        inner.shells.mark(pane_id);
        publish(&mut inner);
    }

    /// Whether `pane_id` holds a shell started from the app.
    pub(crate) fn is_shell(&self, pane_id: &str) -> bool {
        let inner = self.lock();
        let terminal = inner
            .panes
            .get(pane_id)
            .map_or("", |p| &p.facts.terminal_id);
        inner.shells.contains(pane_id, terminal)
    }

    pub(crate) fn has_pane(&self, pane_id: &str) -> bool {
        self.lock().panes.contains_key(pane_id)
    }

    /// Replaces the model with a fresh snapshot, keeping derived state (errors, status ages) of
    /// panes that persist.
    pub(crate) fn reconcile(&self, snapshot: success_response::SessionSnapshot) {
        let now = (self.clock)();
        let mut inner = self.lock();
        inner.workspaces = snapshot
            .workspaces
            .into_iter()
            .map(|w| (w.workspace_id, w.label))
            .collect();
        inner.tabs = snapshot
            .tabs
            .into_iter()
            .map(|t| (t.tab_id, t.label))
            .collect();
        let mut panes = HashMap::new();
        for facts in snapshot.panes.into_iter().map(PaneFacts::from) {
            let previous = inner.panes.remove(&facts.pane_id);
            panes.insert(facts.pane_id.clone(), merge(previous, facts, now));
        }
        inner.panes = panes;
        let Inner { shells, panes, .. } = &mut *inner;
        shells.snapshot(pane_terminals(panes));
        publish(&mut inner);
    }

    /// Replaces the model with a backend's full picture (herdr-core): names and every pane.
    /// Derived state (errors, status ages) of panes that persist is kept.
    pub(crate) fn replace_all(
        &self,
        workspaces: HashMap<String, String>,
        tabs: HashMap<String, String>,
        panes: Vec<Observed>,
    ) {
        let now = (self.clock)();
        let mut inner = self.lock();
        inner.workspaces = workspaces;
        inner.tabs = tabs;
        let mut previous = std::mem::take(&mut inner.panes);
        for observed in panes {
            let prev = previous.remove(&observed.facts.pane_id);
            let record = observe(prev, observed, now);
            inner.panes.insert(record.facts.pane_id.clone(), record);
        }
        let Inner { shells, panes, .. } = &mut *inner;
        shells.snapshot(pane_terminals(panes));
        publish(&mut inner);
    }

    /// Applies one pane's current facts (herdr-core). An agent that goes away (its status
    /// cleared, or its program finished) while working or blocked becomes an error, as with
    /// herdr.
    pub(crate) fn observe(&self, observed: Observed) {
        let now = (self.clock)();
        let mut inner = self.lock();
        let prev = inner.panes.remove(&observed.facts.pane_id);
        let record = observe(prev, observed, now);
        inner.panes.insert(record.facts.pane_id.clone(), record);
        publish(&mut inner);
    }

    /// Forgets a pane (its terminal was removed).
    pub(crate) fn remove_pane(&self, pane_id: &str) {
        let mut inner = self.lock();
        if inner.panes.remove(pane_id).is_some() {
            publish(&mut inner);
        }
    }

    /// Replaces workspace and tab names (herdr-core).
    pub(crate) fn set_names(
        &self,
        workspaces: HashMap<String, String>,
        tabs: HashMap<String, String>,
    ) {
        let mut inner = self.lock();
        if inner.workspaces != workspaces || inner.tabs != tabs {
            inner.workspaces = workspaces;
            inner.tabs = tabs;
            publish(&mut inner);
        }
    }

    /// Applies a refreshed pane (from `pane.get`).
    pub(crate) fn refresh_pane(&self, pane: success_response::PaneInfo) {
        self.upsert(PaneFacts::from(pane));
    }

    fn upsert(&self, facts: PaneFacts) {
        let now = (self.clock)();
        let mut inner = self.lock();
        let previous = inner.panes.remove(&facts.pane_id);
        inner
            .panes
            .insert(facts.pane_id.clone(), merge(previous, facts, now));
        publish(&mut inner);
    }

    pub(crate) fn apply_status(&self, e: subscription_event::PaneAgentStatusChangedEvent) {
        self.set_status(
            &e.pane_id,
            e.display_agent.or(e.agent),
            map_status(&e.agent_status.to_string()),
        );
    }

    fn set_status(&self, pane_id: &str, agent: Option<String>, status: AgentStatus) {
        let now = (self.clock)();
        let mut inner = self.lock();
        let Some(pane) = inner.panes.get_mut(pane_id) else {
            return;
        };
        if agent.is_some() {
            pane.facts.agent = agent;
        }
        // A status for a pane whose agent is gone (and errored) is stale.
        if pane.facts.agent.is_none() {
            return;
        }
        let before = pane.effective_status();
        pane.errored = false;
        pane.facts.status = status;
        if pane.effective_status() != before {
            pane.status_since_ms = now;
        }
        publish(&mut inner);
    }

    pub(crate) fn apply_lifecycle(&self, data: event::EventData) {
        use event::EventData as E;
        let now = (self.clock)();
        let mut inner = self.lock();
        match data {
            E::WorkspaceCreated { workspace }
            | E::WorkspaceUpdated { workspace }
            | E::WorkspaceMetadataUpdated { workspace } => {
                inner
                    .workspaces
                    .insert(workspace.workspace_id, workspace.label);
            }
            E::WorkspaceRenamed {
                workspace_id,
                label,
            } => {
                inner.workspaces.insert(workspace_id, label);
            }
            E::WorkspaceMoved { workspaces, .. } | E::WorkspaceReordered { workspaces, .. } => {
                inner
                    .workspaces
                    .extend(workspaces.into_iter().map(|w| (w.workspace_id, w.label)));
            }
            E::WorkspaceClosed { workspace_id, .. } => {
                inner.workspaces.remove(&workspace_id);
                inner
                    .tabs
                    .retain(|tab_id, _| !tab_id.starts_with(&format!("{workspace_id}:")));
                inner
                    .panes
                    .retain(|_, p| p.facts.workspace_id != workspace_id);
            }
            E::TabCreated { tab } => {
                inner.tabs.insert(tab.tab_id, tab.label);
            }
            E::TabRenamed { tab_id, label, .. } => {
                inner.tabs.insert(tab_id, label);
            }
            E::TabMoved { tabs, .. } => {
                inner
                    .tabs
                    .extend(tabs.into_iter().map(|t| (t.tab_id, t.label)));
            }
            E::TabClosed { tab_id, .. } => {
                inner.tabs.remove(&tab_id);
                inner.panes.retain(|_, p| p.facts.tab_id != tab_id);
            }
            E::PaneCreated { pane } | E::PaneUpdated { pane } => {
                let facts = PaneFacts::from(pane);
                let previous = inner.panes.remove(&facts.pane_id);
                inner
                    .panes
                    .insert(facts.pane_id.clone(), merge(previous, facts, now));
            }
            E::PaneMoved {
                pane,
                previous_pane_id,
                created_tab,
                created_workspace,
                ..
            } => {
                if let Some(tab) = created_tab {
                    inner.tabs.insert(tab.tab_id, tab.label);
                }
                if let Some(ws) = created_workspace {
                    inner.workspaces.insert(ws.workspace_id, ws.label);
                }
                let facts = PaneFacts::from(pane);
                let previous = inner.panes.remove(&previous_pane_id);
                inner
                    .panes
                    .insert(facts.pane_id.clone(), merge(previous, facts, now));
            }
            E::PaneClosed { pane_id, .. } => {
                inner.panes.remove(&pane_id);
            }
            E::PaneExited { pane_id, .. } => {
                if let Some(pane) = inner.panes.get_mut(&pane_id)
                    && pane.facts.agent.is_some()
                    && is_active(pane.facts.status)
                {
                    mark_errored(pane, now);
                }
            }
            E::PaneAgentDetected {
                pane_id,
                agent,
                released,
                final_status,
                ..
            } => {
                if let Some(pane) = inner.panes.get_mut(&pane_id) {
                    if released == Some(true) {
                        let was_active = final_status
                            .map(|s| is_active(map_status(&s.to_string())))
                            .unwrap_or(false)
                            || (pane.facts.agent.is_some() && is_active(pane.facts.status));
                        if was_active {
                            mark_errored(pane, now);
                        }
                        pane.facts.agent = None;
                        pane.facts.status = AgentStatus::Unknown;
                    } else if agent.is_some() {
                        pane.facts.agent = agent;
                        if pane.errored {
                            pane.errored = false;
                            pane.status_since_ms = now;
                        }
                    }
                }
            }
            E::PaneAgentStatusChanged {
                pane_id,
                agent,
                display_agent,
                agent_status,
                ..
            } => {
                drop(inner);
                self.set_status(
                    &pane_id,
                    display_agent.or(agent),
                    map_status(&agent_status.to_string()),
                );
                return;
            }
            E::WorkspaceFocused { .. }
            | E::WorktreeCreated { .. }
            | E::WorktreeOpened { .. }
            | E::WorktreeRemoved { .. }
            | E::TabFocused { .. }
            | E::PaneFocused { .. }
            | E::PaneOutputChanged { .. }
            | E::LayoutUpdated { .. } => return,
        }
        publish(&mut inner);
    }
}

fn observe(prev: Option<PaneRecord>, observed: Observed, now: u64) -> PaneRecord {
    let Observed { mut facts, ended } = observed;
    if let Some(mut prev) = prev {
        let gone = facts.agent.is_none() || ended;
        if gone && !prev.errored && prev.facts.agent.is_some() && is_active(prev.facts.status) {
            mark_errored(&mut prev, now);
            facts.agent = None;
            facts.status = AgentStatus::Unknown;
            prev.facts = facts;
            return prev;
        }
        if ended {
            facts.agent = None;
            facts.status = AgentStatus::Unknown;
        }
        return merge(Some(prev), facts, now);
    }
    if ended {
        facts.agent = None;
        facts.status = AgentStatus::Unknown;
    }
    merge(None, facts, now)
}

fn mark_errored(pane: &mut PaneRecord, now: u64) {
    if !pane.errored {
        pane.errored = true;
        pane.last_agent = pane.facts.agent.clone().or_else(|| pane.last_agent.clone());
        pane.status_since_ms = now;
    }
}

fn merge(previous: Option<PaneRecord>, mut facts: PaneFacts, now: u64) -> PaneRecord {
    let Some(prev) = previous else {
        return PaneRecord {
            facts,
            errored: false,
            last_agent: None,
            status_since_ms: now,
        };
    };
    let prev_status = prev.effective_status();
    // A new agent clears a derived error; otherwise the error sticks until the pane closes.
    let errored = prev.errored && facts.agent.is_none();
    if errored {
        facts.status = AgentStatus::Unknown;
    }
    let mut record = PaneRecord {
        facts,
        errored,
        last_agent: prev.last_agent,
        status_since_ms: prev.status_since_ms,
    };
    if record.effective_status() != prev_status {
        record.status_since_ms = now;
    }
    record
}

fn render(inner: &Inner, pane: &PaneRecord) -> Agent {
    let f = &pane.facts;
    let shell = inner
        .shells
        .contains(&f.pane_id, &f.terminal_id)
        .then(|| SHELL.to_owned());
    Agent {
        pane_id: f.pane_id.clone(),
        terminal_id: f.terminal_id.clone(),
        workspace_id: f.workspace_id.clone(),
        workspace_name: inner
            .workspaces
            .get(&f.workspace_id)
            .cloned()
            .unwrap_or_else(|| f.workspace_id.clone()),
        tab_id: f.tab_id.clone(),
        tab_name: inner
            .tabs
            .get(&f.tab_id)
            .cloned()
            .unwrap_or_else(|| f.tab_id.clone()),
        pane_name: f.name.clone(),
        agent: f
            .agent
            .clone()
            .or_else(|| pane.errored.then(|| pane.last_agent.clone()).flatten())
            .or(shell),
        status: pane.effective_status(),
        status_since_ms: pane.status_since_ms,
    }
}

fn pane_terminals(panes: &HashMap<String, PaneRecord>) -> impl Iterator<Item = (&str, &str)> {
    panes
        .values()
        .map(|p| (p.facts.pane_id.as_str(), p.facts.terminal_id.as_str()))
}

fn publish(inner: &mut Inner) {
    let Inner { shells, panes, .. } = &mut *inner;
    shells.update(pane_terminals(panes));
    let current: HashMap<String, Agent> = inner
        .panes
        .values()
        .filter(|p| {
            p.is_agent()
                || inner
                    .shells
                    .contains(&p.facts.pane_id, &p.facts.terminal_id)
        })
        .map(|p| (p.facts.pane_id.clone(), render(inner, p)))
        .collect();
    let mut removed: Vec<&String> = inner
        .published
        .keys()
        .filter(|id| !current.contains_key(*id))
        .collect();
    removed.sort();
    let removed: Vec<String> = removed.into_iter().cloned().collect();
    let mut changed: Vec<&Agent> = current
        .values()
        .filter(|a| inner.published.get(&a.pane_id) != Some(*a))
        .collect();
    changed.sort_by(|a, b| a.pane_id.cmp(&b.pane_id));
    let changed: Vec<Agent> = changed.into_iter().cloned().collect();
    for pane_id in removed {
        inner
            .log
            .push(Event::AgentRemoved(AgentRemoved { pane_id }));
    }
    for agent in changed {
        inner.log.push(Event::Agent(agent));
    }
    inner.published = current;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    struct Harness {
        store: Store,
        time: Arc<AtomicU64>,
        sub: Subscription,
    }

    impl Harness {
        fn new() -> Self {
            let time = Arc::new(AtomicU64::new(1_000));
            let t = time.clone();
            let store = Store::new(64, Arc::new(move || t.load(Ordering::SeqCst)));
            let sub = store.subscribe(None);
            Self { store, time, sub }
        }

        fn tick(&self, ms: u64) {
            self.time.fetch_add(ms, Ordering::SeqCst);
        }

        fn lifecycle(&self, data: serde_json::Value) {
            self.store
                .apply_lifecycle(serde_json::from_value(data).unwrap());
        }

        fn status(&self, pane: &str, status: &str) {
            let e = json!({"pane_id": pane, "workspace_id": "w1", "agent_status": status});
            self.store.apply_status(serde_json::from_value(e).unwrap());
        }

        fn drain(&mut self) -> Vec<Event> {
            self.sub.drain_ready()
        }

        fn agent(&self, pane: &str) -> Option<Agent> {
            self.store
                .agents()
                .agents
                .into_iter()
                .find(|a| a.pane_id == pane)
        }
    }

    fn pane(id: &str, agent: Option<&str>, status: &str) -> serde_json::Value {
        let mut p = json!({"pane_id": id, "terminal_id": format!("term_{id}"), "workspace_id": "w1",
                           "tab_id": "w1:t1", "focused": false, "agent_status": status, "revision": 0});
        if let Some(a) = agent {
            p["agent"] = json!(a);
        }
        p
    }

    fn snapshot(panes: Vec<serde_json::Value>) -> success_response::SessionSnapshot {
        serde_json::from_value(json!({
            "version": "0.9.5", "protocol": 22, "layouts": [], "agents": [],
            "workspaces": [{"workspace_id": "w1", "number": 1, "label": "api", "focused": true, "pane_count": 1,
                            "tab_count": 1, "active_tab_id": "w1:t1", "agent_status": "unknown"}],
            "tabs": [{"tab_id": "w1:t1", "workspace_id": "w1", "number": 1, "label": "main", "focused": true,
                      "pane_count": 1, "agent_status": "unknown"}],
            "panes": panes
        }))
        .unwrap()
    }

    #[test]
    fn snapshot_publishes_only_agent_panes_with_names() {
        let mut h = Harness::new();
        h.store.reconcile(snapshot(vec![
            pane("w1:p1", Some("claude"), "working"),
            pane("w1:p2", None, "unknown"),
        ]));
        let list = h.store.agents();
        assert_eq!(list.agents.len(), 1);
        let a = &list.agents[0];
        assert_eq!(
            (
                a.workspace_name.as_str(),
                a.tab_name.as_str(),
                a.agent.as_deref()
            ),
            ("api", "main", Some("claude"))
        );
        assert_eq!(a.status, AgentStatus::Working);
        assert!(matches!(&h.drain()[..], [Event::Agent(_)]));
    }

    #[test]
    fn status_changes_publish_once_and_update_since() {
        let mut h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "working")]));
        h.drain();
        h.tick(500);
        h.status("w1:p1", "blocked");
        h.status("w1:p1", "blocked");
        let events = h.drain();
        assert_eq!(events.len(), 1);
        let Event::Agent(a) = &events[0] else {
            panic!()
        };
        assert_eq!((a.status, a.status_since_ms), (AgentStatus::Blocked, 1_500));
    }

    #[test]
    fn agents_sort_blocked_first() {
        let h = Harness::new();
        h.store.reconcile(snapshot(vec![
            pane("w1:p1", Some("a"), "working"),
            pane("w1:p2", Some("b"), "blocked"),
        ]));
        let order: Vec<_> = h
            .store
            .agents()
            .agents
            .into_iter()
            .map(|a| a.status)
            .collect();
        assert_eq!(order, [AgentStatus::Blocked, AgentStatus::Working]);
    }

    #[test]
    fn exit_while_working_becomes_error_and_sticks() {
        let mut h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "working")]));
        h.lifecycle(json!({"type": "pane_exited", "pane_id": "w1:p1", "workspace_id": "w1"}));
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Error);
        // A later snapshot without the agent keeps the error and the agent's name.
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", None, "unknown")]));
        let a = h.agent("w1:p1").unwrap();
        assert_eq!(
            (a.status, a.agent.as_deref()),
            (AgentStatus::Error, Some("claude"))
        );
        assert!(
            h.drain()
                .iter()
                .filter(|e| matches!(e, Event::Agent(a) if a.status == AgentStatus::Error))
                .count()
                == 1
        );
    }

    #[test]
    fn exit_while_idle_is_not_an_error() {
        let h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "idle")]));
        h.lifecycle(json!({"type": "pane_exited", "pane_id": "w1:p1", "workspace_id": "w1"}));
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Idle);
    }

    #[test]
    fn release_mid_task_is_error_release_when_idle_removes_agent() {
        let mut h = Harness::new();
        h.store.reconcile(snapshot(vec![
            pane("w1:p1", Some("claude"), "blocked"),
            pane("w1:p2", Some("codex"), "idle"),
        ]));
        h.drain();
        h.lifecycle(
            json!({"type": "pane_agent_detected", "pane_id": "w1:p1", "workspace_id": "w1",
                           "agent": "claude", "released": true, "final_status": "blocked"}),
        );
        h.lifecycle(
            json!({"type": "pane_agent_detected", "pane_id": "w1:p2", "workspace_id": "w1",
                           "agent": "codex", "released": true, "final_status": "idle"}),
        );
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Error);
        assert!(h.agent("w1:p2").is_none());
        let events = h.drain();
        assert!(events.contains(&Event::AgentRemoved(AgentRemoved {
            pane_id: "w1:p2".into()
        })));
        // Stale status for the errored pane is ignored; a new agent clears the error.
        h.status("w1:p1", "working");
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Error);
        h.lifecycle(json!({"type": "pane_agent_detected", "pane_id": "w1:p1", "workspace_id": "w1", "agent": "claude"}));
        h.status("w1:p1", "working");
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Working);
    }

    #[test]
    fn renames_republish_affected_agents() {
        let mut h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "working")]));
        h.drain();
        h.lifecycle(json!({"type": "workspace_renamed", "workspace_id": "w1", "label": "backend"}));
        let events = h.drain();
        assert!(matches!(&events[..], [Event::Agent(a)] if a.workspace_name == "backend"));
    }

    #[test]
    fn closing_a_pane_removes_its_agent() {
        let mut h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "working")]));
        h.drain();
        h.lifecycle(json!({"type": "pane_closed", "pane_id": "w1:p1", "workspace_id": "w1"}));
        assert_eq!(
            h.drain(),
            [Event::AgentRemoved(AgentRemoved {
                pane_id: "w1:p1".into()
            })]
        );
        assert!(h.store.watched_panes().is_empty());
    }

    #[test]
    fn reconcile_emits_only_differences() {
        let mut h = Harness::new();
        h.store.reconcile(snapshot(vec![
            pane("w1:p1", Some("a"), "working"),
            pane("w1:p2", Some("b"), "idle"),
        ]));
        h.drain();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("a"), "blocked")]));
        let events = h.drain();
        assert_eq!(events.len(), 2);
        assert!(events.contains(&Event::AgentRemoved(AgentRemoved {
            pane_id: "w1:p2".into()
        })));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Agent(a) if a.status == AgentStatus::Blocked))
        );
    }

    #[test]
    fn unknown_herdr_status_names_stay_unknown() {
        assert_eq!(map_status("confused"), AgentStatus::Unknown);
        assert_eq!(map_status("unknown"), AgentStatus::Unknown);
        let h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "unknown")]));
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Unknown);
    }

    #[test]
    fn exit_while_done_is_not_an_error() {
        let h = Harness::new();
        h.store
            .reconcile(snapshot(vec![pane("w1:p1", Some("claude"), "done")]));
        h.lifecycle(json!({"type": "pane_exited", "pane_id": "w1:p1", "workspace_id": "w1"}));
        assert_eq!(h.agent("w1:p1").unwrap().status, AgentStatus::Done);
    }

    fn observed(id: &str, agent: Option<&str>, status: AgentStatus, ended: bool) -> Observed {
        Observed {
            facts: PaneFacts::new(
                id.into(),
                id.into(),
                "sp1".into(),
                "tb1".into(),
                None,
                agent.map(str::to_owned),
                status,
            ),
            ended,
        }
    }

    fn names() -> (HashMap<String, String>, HashMap<String, String>) {
        (
            HashMap::from([("sp1".to_owned(), "Kelpie".to_owned())]),
            HashMap::from([("tb1".to_owned(), "1".to_owned())]),
        )
    }

    #[test]
    fn observed_panes_publish_agents_with_names() {
        let mut h = Harness::new();
        let (ws, tabs) = names();
        h.store.replace_all(
            ws,
            tabs,
            vec![
                observed("t1", Some("claude"), AgentStatus::Working, false),
                observed("t2", None, AgentStatus::Unknown, false),
            ],
        );
        let list = h.store.agents();
        assert_eq!(list.agents.len(), 1);
        assert_eq!(
            (
                list.agents[0].workspace_name.as_str(),
                list.agents[0].tab_name.as_str()
            ),
            ("Kelpie", "1")
        );
        h.drain();
        h.store.set_names(
            HashMap::from([("sp1".to_owned(), "Renamed".to_owned())]),
            HashMap::from([("tb1".to_owned(), "1".to_owned())]),
        );
        assert!(matches!(&h.drain()[..], [Event::Agent(a)] if a.workspace_name == "Renamed"));
    }

    #[test]
    fn observed_agent_gone_mid_task_is_error_and_idle_one_leaves() {
        let mut h = Harness::new();
        let (ws, tabs) = names();
        h.store.replace_all(
            ws,
            tabs,
            vec![
                observed("t1", Some("claude"), AgentStatus::Blocked, false),
                observed("t2", Some("codex"), AgentStatus::Idle, false),
            ],
        );
        h.drain();
        h.store
            .observe(observed("t1", None, AgentStatus::Unknown, false));
        h.store
            .observe(observed("t2", None, AgentStatus::Unknown, false));
        let a = h.agent("t1").unwrap();
        assert_eq!(
            (a.status, a.agent.as_deref()),
            (AgentStatus::Error, Some("claude"))
        );
        assert!(h.agent("t2").is_none());
        // Finishing keeps the error; a new agent in the terminal clears it.
        h.store
            .observe(observed("t1", None, AgentStatus::Unknown, true));
        assert_eq!(h.agent("t1").unwrap().status, AgentStatus::Error);
        h.store
            .observe(observed("t1", Some("claude"), AgentStatus::Idle, false));
        assert_eq!(h.agent("t1").unwrap().status, AgentStatus::Idle);
        h.store.remove_pane("t1");
        assert!(h.agent("t1").is_none());
        assert!(h.drain().contains(&Event::AgentRemoved(AgentRemoved {
            pane_id: "t1".into()
        })));
    }

    #[test]
    fn finished_while_working_is_error_finished_while_done_is_not() {
        let h = Harness::new();
        let (ws, tabs) = names();
        h.store.replace_all(
            ws,
            tabs,
            vec![
                observed("t1", Some("claude"), AgentStatus::Working, false),
                observed("t2", Some("claude"), AgentStatus::Done, false),
            ],
        );
        h.store
            .observe(observed("t1", Some("claude"), AgentStatus::Working, true));
        h.store
            .observe(observed("t2", Some("claude"), AgentStatus::Done, true));
        assert_eq!(h.agent("t1").unwrap().status, AgentStatus::Error);
        assert!(h.agent("t2").is_none());
    }

    #[test]
    fn agents_break_ties_on_status_since_then_pane_id() {
        let h = Harness::new();
        h.store.reconcile(snapshot(vec![
            pane("w1:p2", Some("b"), "blocked"),
            pane("w1:p1", Some("a"), "blocked"),
        ]));
        let agents = h.store.agents().agents;
        assert_eq!(agents[0].status_since_ms, agents[1].status_since_ms);
        assert_eq!(
            agents.into_iter().map(|a| a.pane_id).collect::<Vec<_>>(),
            ["w1:p1", "w1:p2"]
        );

        h.tick(500);
        h.status("w1:p1", "working");
        h.tick(500);
        h.status("w1:p1", "blocked");
        let agents = h.store.agents().agents;
        assert!(agents.iter().all(|a| a.status == AgentStatus::Blocked));
        assert!(agents[0].status_since_ms < agents[1].status_since_ms);
        assert_eq!(
            agents
                .iter()
                .map(|a| a.pane_id.as_str())
                .collect::<Vec<_>>(),
            ["w1:p2", "w1:p1"]
        );
    }
}
