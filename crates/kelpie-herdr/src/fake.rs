//! A scriptable fake herdr server for integration tests (feature `fake`).
//!
//! It speaks herdr's wire format (one request per connection; subscriptions stream events) and
//! keeps a JSON snapshot that tests mutate. Mutations emit the events real herdr would emit to
//! matching subscribers.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Notify, mpsc},
    task::JoinHandle,
};

use crate::line::{Line, read_line};

#[derive(Debug, Clone)]
enum Filter {
    /// Lifecycle event types (dotted names, e.g. `pane.created`).
    Lifecycle(Vec<String>),
    /// `pane.agent_status_changed` for one pane.
    Status(String),
}

#[derive(Debug)]
struct Subscriber {
    filters: Vec<Filter>,
    tx: mpsc::UnboundedSender<Option<String>>,
}

/// How a fake agent kind behaves when started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeAgent {
    /// Starts and becomes ready for input.
    Ready,
    /// Starts and asks a question first (`blocked`).
    Blocked,
}

#[derive(Debug, Clone)]
struct Launch {
    kind: String,
    pane_id: String,
    behavior: Option<FakeAgent>,
    polls: u32,
}

#[derive(Debug)]
struct State {
    version: String,
    protocol: u32,
    workspaces: BTreeMap<String, Value>,
    tabs: BTreeMap<String, Value>,
    panes: BTreeMap<String, Value>,
    subscribers: Vec<Subscriber>,
    requests: Vec<(String, Value)>,
    screens: BTreeMap<String, String>,
    agents: BTreeMap<String, FakeAgent>,
    launches: BTreeMap<String, Launch>,
    next_id: u32,
}

#[derive(Debug)]
pub struct FakeHerdr {
    path: PathBuf,
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    accept: JoinHandle<()>,
}

impl Drop for FakeHerdr {
    /// Like a herdr process exiting: stop accepting and close every open subscription.
    fn drop(&mut self) {
        self.accept.abort();
        if let Ok(mut state) = self.state.lock() {
            for s in state.subscribers.drain(..) {
                let _ = s.tx.send(None);
            }
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl FakeHerdr {
    /// Starts a fake herdr 0.9.5 (protocol 22) listening at `path`.
    pub fn start(path: impl Into<PathBuf>) -> Self {
        Self::start_with_version(path, "0.9.5", 22)
    }

    /// Starts a fake reporting the given version and protocol.
    pub fn start_with_version(path: impl Into<PathBuf>, version: &str, protocol: u32) -> Self {
        let path = path.into();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind fake herdr socket");
        let state = Arc::new(Mutex::new(State {
            version: version.to_owned(),
            protocol,
            workspaces: BTreeMap::new(),
            tabs: BTreeMap::new(),
            panes: BTreeMap::new(),
            subscribers: Vec::new(),
            requests: Vec::new(),
            screens: BTreeMap::new(),
            agents: BTreeMap::new(),
            launches: BTreeMap::new(),
            next_id: 100,
        }));
        let changed = Arc::new(Notify::new());
        let accept = tokio::spawn(accept_loop(listener, state.clone(), changed.clone()));
        Self {
            path,
            state,
            changed,
            accept,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds a workspace with one tab (`{ws}:t1`).
    pub fn add_workspace(&self, workspace_id: &str, label: &str) {
        let tab_id = format!("{workspace_id}:t1");
        let workspace = json!({
            "workspace_id": workspace_id, "number": 1, "label": label, "focused": false,
            "pane_count": 0, "tab_count": 1, "active_tab_id": tab_id, "agent_status": "unknown"
        });
        let tab = json!({
            "tab_id": tab_id, "workspace_id": workspace_id, "number": 1, "label": "1",
            "focused": false, "pane_count": 0, "agent_status": "unknown"
        });
        let mut state = self.lock();
        state
            .workspaces
            .insert(workspace_id.to_owned(), workspace.clone());
        state.tabs.insert(tab_id, tab);
        emit_lifecycle(
            &mut state,
            "workspace.created",
            json!({"type": "workspace_created", "workspace": workspace}),
        );
    }

    pub fn rename_workspace(&self, workspace_id: &str, label: &str) {
        let mut state = self.lock();
        if let Some(ws) = state.workspaces.get_mut(workspace_id) {
            ws["label"] = json!(label);
        }
        emit_lifecycle(
            &mut state,
            "workspace.renamed",
            json!({"type": "workspace_renamed", "workspace_id": workspace_id, "label": label}),
        );
    }

    /// Adds a pane to the first tab of `workspace_id`, optionally running `agent`.
    pub fn add_pane(&self, pane_id: &str, workspace_id: &str, agent: Option<&str>, status: &str) {
        let mut pane = json!({
            "pane_id": pane_id, "terminal_id": format!("term_{pane_id}"), "workspace_id": workspace_id,
            "tab_id": format!("{workspace_id}:t1"), "focused": false, "agent_status": status, "revision": 0
        });
        if let Some(agent) = agent {
            pane["agent"] = json!(agent);
        }
        let mut state = self.lock();
        state.panes.insert(pane_id.to_owned(), pane.clone());
        emit_lifecycle(
            &mut state,
            "pane.created",
            json!({"type": "pane_created", "pane": pane}),
        );
    }

    /// Sets a pane's agent (as herdr's detection would) and emits `pane.agent_detected`.
    pub fn detect_agent(&self, pane_id: &str, agent: &str) {
        let mut state = self.lock();
        let Some(pane) = state.panes.get_mut(pane_id) else {
            return;
        };
        pane["agent"] = json!(agent);
        let workspace_id = pane["workspace_id"].clone();
        emit_lifecycle(
            &mut state,
            "pane.agent_detected",
            json!({"type": "pane_agent_detected", "pane_id": pane_id, "workspace_id": workspace_id, "agent": agent}),
        );
    }

    /// Releases a pane's agent (its process went away) and emits `pane.agent_detected` with
    /// `released: true` and the status it last had.
    pub fn release_agent(&self, pane_id: &str) {
        let mut state = self.lock();
        let Some(pane) = state.panes.get_mut(pane_id) else {
            return;
        };
        let agent = pane.as_object_mut().and_then(|p| p.remove("agent"));
        let final_status = std::mem::replace(&mut pane["agent_status"], json!("unknown"));
        let workspace_id = pane["workspace_id"].clone();
        emit_lifecycle(
            &mut state,
            "pane.agent_detected",
            json!({"type": "pane_agent_detected", "pane_id": pane_id, "workspace_id": workspace_id,
                   "agent": agent, "released": true, "final_status": final_status}),
        );
    }

    /// Changes a pane's agent status and notifies its status subscribers.
    pub fn set_status(&self, pane_id: &str, status: &str) {
        let mut state = self.lock();
        let Some(pane) = state.panes.get_mut(pane_id) else {
            return;
        };
        pane["agent_status"] = json!(status);
        let mut data = json!({"pane_id": pane_id, "workspace_id": pane["workspace_id"], "agent_status": status});
        if let Some(agent) = pane.get("agent") {
            data["agent"] = agent.clone();
        }
        let line = json!({"event": "pane.agent_status_changed", "data": data}).to_string();
        state.subscribers.retain(|s| {
            let wants = s
                .filters
                .iter()
                .any(|f| matches!(f, Filter::Status(p) if p == pane_id));
            !wants || s.tx.send(Some(line.clone())).is_ok()
        });
    }

    /// Changes a pane's status in the snapshot only, without emitting any event (a change the
    /// bridge can only learn about from a fresh snapshot).
    pub fn set_status_silently(&self, pane_id: &str, status: &str) {
        if let Some(pane) = self.lock().panes.get_mut(pane_id) {
            pane["agent_status"] = json!(status);
        }
    }

    /// Marks a pane's process as exited (`pane.exited`).
    pub fn exit_pane(&self, pane_id: &str) {
        let mut state = self.lock();
        let Some(pane) = state.panes.get(pane_id) else {
            return;
        };
        let data = json!({"type": "pane_exited", "pane_id": pane_id, "workspace_id": pane["workspace_id"]});
        emit_lifecycle(&mut state, "pane.exited", data);
    }

    /// Closes a pane (`pane.closed`) and ends its status subscriptions, as herdr does.
    pub fn close_pane(&self, pane_id: &str) {
        let mut state = self.lock();
        let Some(pane) = state.panes.remove(pane_id) else {
            return;
        };
        let data = json!({"type": "pane_closed", "pane_id": pane_id, "workspace_id": pane["workspace_id"]});
        emit_lifecycle(&mut state, "pane.closed", data);
        state.subscribers.retain(|s| {
            let ends = s
                .filters
                .iter()
                .any(|f| matches!(f, Filter::Status(p) if p == pane_id));
            if ends {
                let _ = s.tx.send(None);
            }
            !ends
        });
    }

    /// Sends `events_lost` to every subscriber and disconnects them.
    pub fn lose_events(&self) {
        let mut state = self.lock();
        for s in state.subscribers.drain(..) {
            let line = json!({"id": "kelpie", "error": {"code": "events_lost", "message": "subscriber lagged"}});
            let _ = s.tx.send(Some(line.to_string()));
            let _ = s.tx.send(None);
        }
    }

    /// Number of live subscriber connections.
    pub fn subscriber_count(&self) -> usize {
        self.lock()
            .subscribers
            .iter()
            .filter(|s| !s.tx.is_closed())
            .count()
    }

    /// Number of live status subscriptions for `pane_id`.
    pub fn status_subscribers(&self, pane_id: &str) -> usize {
        self.lock()
            .subscribers
            .iter()
            .filter(|s| {
                !s.tx.is_closed()
                    && s.filters
                        .iter()
                        .any(|f| matches!(f, Filter::Status(p) if p == pane_id))
            })
            .count()
    }

    /// Makes `pane_id` report an agent session, as herdr's agent integrations do: `kind` is `id`
    /// or `path`.
    pub fn set_agent_session(&self, pane_id: &str, kind: &str, value: &str) {
        if let Some(pane) = self.lock().panes.get_mut(pane_id) {
            let agent = pane["agent"].clone();
            pane["agent_session"] =
                json!({"source": "hook", "agent": agent, "kind": kind, "value": value});
        }
    }

    /// Sets the text `pane.read` returns for `pane_id`.
    pub fn set_screen(&self, pane_id: &str, text: &str) {
        self.lock()
            .screens
            .insert(pane_id.to_owned(), text.to_owned());
    }

    /// Makes agent kind `kind` installed: `agent.start` of it behaves as `behavior`. Kinds not
    /// installed never start (the shell answers "command not found").
    pub fn install_agent(&self, kind: &str, behavior: FakeAgent) {
        self.lock().agents.insert(kind.to_owned(), behavior);
    }

    /// Parameters of every request for `method`, in order.
    pub fn requests(&self, method: &str) -> Vec<Value> {
        self.lock()
            .requests
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// Methods received so far, in order.
    pub fn methods(&self) -> Vec<String> {
        self.lock()
            .requests
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    /// Waits until `pred` holds (re-checked after every request or subscription change), or panics
    /// after 10 seconds.
    pub async fn wait_until(&self, what: &str, pred: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let notified = self.changed.notified();
            if pred(self) {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() && !pred(self) {
                panic!("timed out waiting for: {what}");
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("fake herdr state poisoned")
    }
}

fn emit_lifecycle(state: &mut State, dotted: &str, data: Value) {
    let kind = data["type"]
        .as_str()
        .expect("event data has a type")
        .to_owned();
    let line = json!({"event": kind, "data": data}).to_string();
    state.subscribers.retain(|s| {
        let wants = s
            .filters
            .iter()
            .any(|f| matches!(f, Filter::Lifecycle(types) if types.iter().any(|t| t == dotted)));
        !wants || s.tx.send(Some(line.clone())).is_ok()
    });
}

async fn accept_loop(listener: UnixListener, state: Arc<Mutex<State>>, changed: Arc<Notify>) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(handle(stream, state.clone(), changed.clone()));
    }
}

async fn handle(stream: UnixStream, state: Arc<Mutex<State>>, changed: Arc<Notify>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let Ok(Line::Complete(line)) = read_line(&mut reader, 1024 * 1024).await else {
        return;
    };
    let Ok(request) = serde_json::from_slice::<Value>(&line) else {
        return;
    };
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or_default().to_owned();
    let params = request["params"].clone();

    let reply = |result: Result<Value, (&str, String)>| match result {
        Ok(result) => json!({"id": id, "result": result}).to_string() + "\n",
        Err((code, message)) => {
            json!({"id": id, "error": {"code": code, "message": message}}).to_string() + "\n"
        }
    };

    let mut events = None;
    let response = {
        let mut st = state.lock().expect("fake herdr state poisoned");
        st.requests.push((method.clone(), params.clone()));
        let response = match method.as_str() {
            "ping" => reply(Ok(
                json!({"type": "pong", "version": st.version, "protocol": st.protocol}),
            )),
            "session.snapshot" => reply(Ok(json!({"type": "session_snapshot", "snapshot": {
                "version": st.version, "protocol": st.protocol,
                "workspaces": st.workspaces.values().collect::<Vec<_>>(),
                "tabs": st.tabs.values().collect::<Vec<_>>(),
                "panes": st.panes.values().collect::<Vec<_>>(),
                "layouts": [], "agents": []
            }}))),
            "pane.get" => match st.panes.get(params["pane_id"].as_str().unwrap_or_default()) {
                Some(pane) => reply(Ok(json!({"type": "pane_info", "pane": pane}))),
                None => reply(Err(("pane_not_found", "no such pane".into()))),
            },
            "pane.read" => {
                let pane_id = params["pane_id"].as_str().unwrap_or_default();
                match st.panes.get(pane_id) {
                    Some(pane) => reply(Ok(json!({"type": "pane_read", "read": {
                        "pane_id": pane_id,
                        "workspace_id": pane["workspace_id"],
                        "tab_id": pane["tab_id"],
                        "source": params["source"],
                        "format": "text",
                        "text": st.screens.get(pane_id).cloned().unwrap_or_default(),
                        "revision": 1,
                        "truncated": false,
                    }}))),
                    None => reply(Err(("pane_not_found", "no such pane".into()))),
                }
            }
            "pane.send_input" => {
                if st
                    .panes
                    .contains_key(params["pane_id"].as_str().unwrap_or_default())
                {
                    reply(Ok(json!({"type": "ok"})))
                } else {
                    reply(Err(("pane_not_found", "no such pane".into())))
                }
            }
            "workspace.create" => reply(Ok(create_workspace(&mut st, &params))),
            "tab.create" => reply(create_tab(&mut st, &params)),
            "workspace.close" => {
                let id = params["workspace_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if st.workspaces.remove(&id).is_some() {
                    st.tabs.retain(|_, t| t["workspace_id"] != id.as_str());
                    close_panes_where(&mut st, |p| p["workspace_id"] == id.as_str());
                    reply(Ok(json!({"type": "ok"})))
                } else {
                    reply(Err(("workspace_not_found", format!("no workspace {id}"))))
                }
            }
            "tab.close" => {
                let id = params["tab_id"].as_str().unwrap_or_default().to_owned();
                if st.tabs.remove(&id).is_some() {
                    close_panes_where(&mut st, |p| p["tab_id"] == id.as_str());
                    reply(Ok(json!({"type": "ok"})))
                } else {
                    reply(Err(("tab_not_found", format!("no tab {id}"))))
                }
            }
            "pane.close" => {
                let id = params["pane_id"].as_str().unwrap_or_default().to_owned();
                if st.panes.contains_key(&id) {
                    close_panes_where(&mut st, |p| p["pane_id"] == id.as_str());
                    reply(Ok(json!({"type": "ok"})))
                } else {
                    reply(Err(("pane_not_found", "no such pane".into())))
                }
            }
            "workspace.list" => reply(Ok(json!({"type": "workspace_list",
                "workspaces": st.workspaces.values().collect::<Vec<_>>()}))),
            "pane.list" => reply(Ok(json!({"type": "pane_list",
                "panes": st.panes.values().collect::<Vec<_>>()}))),
            "pane.process_info" => {
                let pane_id = params["pane_id"].as_str().unwrap_or_default();
                let running = st
                    .launches
                    .values()
                    .any(|l| l.pane_id == pane_id && l.behavior.is_some());
                let mut processes = vec![json!({"pid": 100, "name": "zsh"})];
                if running {
                    processes = vec![json!({"pid": 200, "name": "agent"})];
                }
                reply(Ok(json!({"type": "pane_process_info", "process_info": {
                    "pane_id": pane_id, "shell_pid": 100, "foreground_processes": processes
                }})))
            }
            "agent.start" => reply(start_agent(&mut st, &params)),
            "agent.get" => reply(get_agent(
                &mut st,
                params["target"].as_str().unwrap_or_default(),
            )),
            "agent.prompt" => {
                let target = params["target"].as_str().unwrap_or_default();
                match st.launches.get(target) {
                    Some(l) if l.behavior == Some(FakeAgent::Ready) => {
                        let info = agent_info(&st, target, l, "idle");
                        reply(Ok(json!({"type": "agent_prompted", "agent": info})))
                    }
                    Some(_) => reply(Err(("agent_not_ready", "agent is not ready".into()))),
                    None => reply(Err(("agent_not_found", format!("no agent {target}")))),
                }
            }
            "events.subscribe" => match parse_filters(&st, &params) {
                Ok(filters) => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    st.subscribers.push(Subscriber { filters, tx });
                    events = Some(rx);
                    reply(Ok(json!({"type": "subscription_started"})))
                }
                Err(e) => reply(Err(e)),
            },
            other => reply(Err((
                "unknown_method",
                format!("fake herdr does not implement {other}"),
            ))),
        };
        changed.notify_waiters();
        response
    };

    if write.write_all(response.as_bytes()).await.is_err() {
        return;
    }
    if let Some(mut rx) = events {
        while let Some(Some(line)) = rx.recv().await {
            if write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
        drop(rx);
        changed.notify_waiters();
    }
}

fn create_workspace(st: &mut State, params: &Value) -> Value {
    st.next_id += 1;
    let ws = format!("w{}", st.next_id);
    let label = params["label"].as_str().unwrap_or("workspace");
    let tab_id = format!("{ws}:t1");
    let workspace = json!({
        "workspace_id": ws, "number": st.next_id, "label": label, "focused": false,
        "pane_count": 1, "tab_count": 1, "active_tab_id": tab_id, "agent_status": "unknown"
    });
    st.workspaces.insert(ws.clone(), workspace.clone());
    emit_lifecycle(
        st,
        "workspace.created",
        json!({"type": "workspace_created", "workspace": workspace}),
    );
    let (tab, pane) = new_tab(st, &ws, &tab_id, label, &params["cwd"]);
    json!({"type": "workspace_created", "workspace": workspace, "tab": tab, "root_pane": pane})
}

fn create_tab(st: &mut State, params: &Value) -> Result<Value, (&'static str, String)> {
    let ws = params["workspace_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if !st.workspaces.contains_key(&ws) {
        return Err(("workspace_not_found", format!("no workspace {ws}")));
    }
    st.next_id += 1;
    let tab_id = format!("{ws}:t{}", st.next_id);
    let label = params["label"].as_str().unwrap_or("tab");
    let (tab, pane) = new_tab(st, &ws, &tab_id, label, &params["cwd"]);
    Ok(json!({"type": "tab_created", "tab": tab, "root_pane": pane}))
}

fn new_tab(st: &mut State, ws: &str, tab_id: &str, label: &str, cwd: &Value) -> (Value, Value) {
    st.next_id += 1;
    let pane_id = format!("{ws}:p{}", st.next_id);
    let tab = json!({
        "tab_id": tab_id, "workspace_id": ws, "number": 1, "label": label,
        "focused": false, "pane_count": 1, "agent_status": "unknown"
    });
    let pane = json!({
        "pane_id": pane_id, "terminal_id": format!("term_{pane_id}"), "workspace_id": ws,
        "tab_id": tab_id, "focused": false, "agent_status": "unknown", "revision": 0, "cwd": cwd
    });
    st.tabs.insert(tab_id.to_owned(), tab.clone());
    st.panes.insert(pane_id, pane.clone());
    emit_lifecycle(
        st,
        "pane.created",
        json!({"type": "pane_created", "pane": pane}),
    );
    (tab, pane)
}

fn close_panes_where(st: &mut State, pred: impl Fn(&Value) -> bool) {
    let closed: Vec<(String, Value)> = st
        .panes
        .iter()
        .filter(|(_, p)| pred(p))
        .map(|(id, p)| (id.clone(), p["workspace_id"].clone()))
        .collect();
    for (pane_id, workspace_id) in closed {
        st.panes.remove(&pane_id);
        st.launches.retain(|_, l| l.pane_id != pane_id);
        emit_lifecycle(
            st,
            "pane.closed",
            json!({"type": "pane_closed", "pane_id": pane_id, "workspace_id": workspace_id}),
        );
    }
}

fn agent_info(st: &State, name: &str, launch: &Launch, status: &str) -> Value {
    let pane = &st.panes[&launch.pane_id];
    let pending = launch.polls == 0;
    json!({
        "name": name, "agent": launch.kind, "agent_status": status, "pane_id": launch.pane_id,
        "workspace_id": pane["workspace_id"], "tab_id": pane["tab_id"],
        "terminal_id": pane["terminal_id"], "focused": false, "revision": 0,
        "state_change_seq": 0, "launch_pending": pending,
        "interactive_ready": !pending && status == "idle"
    })
}

fn start_agent(st: &mut State, params: &Value) -> Result<Value, (&'static str, String)> {
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let kind = params["kind"].as_str().unwrap_or_default().to_owned();
    let pane_id = params["pane_id"].as_str().unwrap_or_default().to_owned();
    if !st.panes.contains_key(&pane_id) {
        return Err((
            "agent_pane_not_found",
            format!("agent target pane {pane_id} not found"),
        ));
    }
    if st.launches.contains_key(&name) {
        return Err((
            "agent_name_taken",
            format!("agent name {name} is already used"),
        ));
    }
    let behavior = st.agents.get(&kind).copied();
    if behavior.is_none() {
        st.screens.insert(
            pane_id.clone(),
            format!("$ {kind}\nzsh: command not found: {kind}\n$ "),
        );
    }
    let launch = Launch {
        kind,
        pane_id,
        behavior,
        polls: 0,
    };
    let info = agent_info(st, &name, &launch, "unknown");
    st.launches.insert(name, launch);
    Ok(json!({"type": "agent_started", "agent": info, "argv": [params["kind"]]}))
}

/// `agent.get`: the first poll after a start still sees the launch pending; then the agent is
/// detected (with its pane events) unless it is not installed.
fn get_agent(st: &mut State, name: &str) -> Result<Value, (&'static str, String)> {
    let Some(launch) = st.launches.get_mut(name) else {
        return Err(("agent_not_found", format!("agent target {name} not found")));
    };
    let Some(behavior) = launch.behavior else {
        return Err(("agent_not_found", format!("agent target {name} not found")));
    };
    launch.polls += 1;
    let launch = launch.clone();
    let status = match (launch.polls, behavior) {
        (1, _) => "unknown",
        (_, FakeAgent::Ready) => "idle",
        (_, FakeAgent::Blocked) => "blocked",
    };
    if launch.polls == 2
        && let Some(pane) = st.panes.get_mut(&launch.pane_id)
    {
        pane["agent"] = json!(launch.kind);
        pane["agent_status"] = json!(status);
        let workspace_id = pane["workspace_id"].clone();
        emit_lifecycle(
            st,
            "pane.agent_detected",
            json!({"type": "pane_agent_detected", "pane_id": launch.pane_id,
                   "workspace_id": workspace_id, "agent": launch.kind}),
        );
    }
    Ok(json!({"type": "agent_info", "agent": agent_info(st, name, &launch, status)}))
}

fn parse_filters(state: &State, params: &Value) -> Result<Vec<Filter>, (&'static str, String)> {
    let subs = params["subscriptions"]
        .as_array()
        .ok_or(("invalid_params", "subscriptions missing".to_owned()))?;
    let mut lifecycle = Vec::new();
    let mut filters = Vec::new();
    for sub in subs {
        let kind = sub["type"]
            .as_str()
            .ok_or(("invalid_params", "subscription type missing".to_owned()))?;
        if kind == "pane.agent_status_changed" {
            let pane = sub["pane_id"]
                .as_str()
                .ok_or(("invalid_params", "pane_id required".to_owned()))?;
            if !state.panes.contains_key(pane) {
                return Err(("pane_not_found", format!("no pane {pane}")));
            }
            filters.push(Filter::Status(pane.to_owned()));
        } else {
            lifecycle.push(kind.to_owned());
        }
    }
    if !lifecycle.is_empty() {
        filters.push(Filter::Lifecycle(lifecycle));
    }
    Ok(filters)
}
