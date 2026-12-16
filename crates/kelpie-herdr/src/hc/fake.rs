//! A scriptable fake herdr-core for integration tests (feature `fake`).
//!
//! It speaks herdr-core's JSON-RPC over a unix socket and keeps terminals as JSON that tests
//! change; each change is sent to matching subscribers as the event the real core sends. The
//! event shapes are the ones herdr-core 0.1.23 was seen to send (`created` with the whole
//! terminal, `status` with the new record, `finished`, `removed`, ...).

use std::{
    collections::{BTreeMap, BTreeSet},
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

/// How a fake agent behaves once its command runs in a new terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeAgent {
    /// Reports `idle`: ready for a prompt.
    Ready,
    /// Reports `blocked` (asks a question first).
    Blocked,
    /// Never reports a status.
    Silent,
}

#[derive(Debug, Clone)]
struct Filter {
    terminal: Option<String>,
    docs: Vec<String>,
}

impl Filter {
    fn wants_terminal(&self, address: &str) -> bool {
        match &self.terminal {
            Some(t) => t == address,
            None => self.docs.is_empty(),
        }
    }

    fn wants_doc(&self, name: &str) -> bool {
        self.docs.iter().any(|d| d == name)
    }
}

#[derive(Debug)]
struct Subscriber {
    filter: Filter,
    tx: mpsc::UnboundedSender<Option<String>>,
}

#[derive(Debug)]
struct State {
    version: String,
    terminals: BTreeMap<String, Value>,
    screens: BTreeMap<String, String>,
    docs: BTreeMap<String, (Value, u64)>,
    subscribers: Vec<Subscriber>,
    requests: Vec<(String, Value)>,
    /// Agent commands that are installed, and how they behave.
    agents: BTreeMap<String, FakeAgent>,
    seq: u64,
    next_id: u32,
}

impl State {
    fn emit(&mut self, terminal: &str, kind: &str, data: Value) {
        self.seq += 1;
        let line = json!({"jsonrpc": "2.0", "method": "event",
                          "params": {"seq": self.seq, "terminal": terminal, "type": kind, "data": data}})
        .to_string();
        self.subscribers.retain(|s| {
            !s.filter.wants_terminal(terminal) || s.tx.send(Some(line.clone())).is_ok()
        });
    }

    fn emit_doc(&mut self, name: &str) {
        self.seq += 1;
        let (value, version) = self.docs.get(name).cloned().unwrap_or((Value::Null, 0));
        let line = json!({"jsonrpc": "2.0", "method": "event",
                          "params": {"seq": self.seq, "type": "doc", "name": name,
                                     "data": {"name": name, "value": value, "version": version}}})
        .to_string();
        self.subscribers
            .retain(|s| !s.filter.wants_doc(name) || s.tx.send(Some(line.clone())).is_ok());
    }

    fn set_status(&mut self, address: &str, status: Value) {
        let Some(t) = self.terminals.get_mut(address) else {
            return;
        };
        if t["status"] == status {
            return;
        }
        t["status"] = status.clone();
        if !status.is_null() {
            t["reported"] = json!(true);
        }
        self.emit(
            address,
            "status",
            json!({"records": {}, "reported": true, "status": status, "status_ms": 0}),
        );
    }

    fn finish(&mut self, address: &str, reason: &str, exit_code: Value) {
        self.set_status(address, Value::Null);
        let Some(t) = self.terminals.get_mut(address) else {
            return;
        };
        if t["state"] == "finished" {
            return;
        }
        t["state"] = json!("finished");
        t["foreground"] = Value::Null;
        t["reason"] = json!(reason);
        t["exit_code"] = exit_code.clone();
        self.emit(
            address,
            "finished",
            json!({"exit_code": exit_code, "finished_ms": 0, "reason": reason, "signal": null}),
        );
    }
}

/// A fake herdr-core listening on a unix socket.
#[derive(Debug)]
pub struct FakeCore {
    path: PathBuf,
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    accept: JoinHandle<()>,
}

impl Drop for FakeCore {
    /// Like the core exiting: stop accepting and end every subscription.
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

/// A terminal to add with [`FakeCore::add_terminal`].
#[derive(Debug, Clone, Default)]
pub struct FakeTerminal {
    pub address: String,
    pub space: Option<String>,
    pub tab: Option<String>,
    /// The desktop app's `where` label (`Space / Tab`).
    pub place: Option<String>,
    pub cwd: String,
    pub title: String,
    /// `(app, state)`: the reported status, if any.
    pub status: Option<(String, String)>,
    pub foreground_pid: Option<i64>,
    pub parent: Option<String>,
}

impl FakeTerminal {
    /// An agent terminal in the desktop app's `space` and `tab`.
    pub fn agent(address: &str, space: &str, tab: &str, app: &str, state: &str) -> Self {
        Self {
            address: address.into(),
            space: Some(space.into()),
            tab: Some(tab.into()),
            cwd: "/work".into(),
            status: Some((app.into(), state.into())),
            ..Self::default()
        }
    }

    /// A plain shell in the desktop app's `space` and `tab`.
    pub fn shell(address: &str, space: &str, tab: &str) -> Self {
        Self {
            address: address.into(),
            space: Some(space.into()),
            tab: Some(tab.into()),
            cwd: "/work".into(),
            ..Self::default()
        }
    }

    pub fn place(mut self, place: &str) -> Self {
        self.place = Some(place.into());
        self
    }

    fn to_json(&self) -> Value {
        let mut labels = serde_json::Map::new();
        if let Some(space) = &self.space {
            labels.insert(super::SPACE_LABEL.into(), json!(space));
        }
        if let Some(tab) = &self.tab {
            labels.insert(super::TAB_LABEL.into(), json!(tab));
        }
        if let Some(place) = &self.place {
            labels.insert("where".into(), json!(place));
        }
        let status = self.status.as_ref().map_or(
            Value::Null,
            |(app, state)| json!({"app": app, "state": state}),
        );
        json!({
            "address": self.address, "argv": ["/bin/zsh"], "cwd": self.cwd, "labels": labels,
            "state": "live", "name": null, "title": self.title, "status": status,
            "reported": !status.is_null(), "parent": self.parent, "turn": 0,
            "created_ms": 0, "screen": "exact", "cols": 120, "rows": 40,
            "foreground": {"pid": self.foreground_pid.unwrap_or(4242), "name": "zsh",
                           "argv": ["zsh"], "cwd": self.cwd},
        })
    }
}

impl FakeCore {
    /// Starts a fake herdr-core 0.1.23 at `path`.
    pub fn start(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind fake herdr-core socket");
        let state = Arc::new(Mutex::new(State {
            version: "0.1.23".into(),
            terminals: BTreeMap::new(),
            screens: BTreeMap::new(),
            docs: BTreeMap::new(),
            subscribers: Vec::new(),
            requests: Vec::new(),
            agents: BTreeMap::new(),
            seq: 100,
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

    /// Changes the state, waking [`Self::wait_until`].
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let r = f(&mut self.state.lock().expect("fake state"));
        self.changed.notify_waiters();
        r
    }

    /// Looks at the state (without waking anyone: `wait_until` calls this from its predicate).
    fn read<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().expect("fake state"))
    }

    /// Adds a terminal (emits `created`).
    pub fn add_terminal(&self, terminal: FakeTerminal) {
        let value = terminal.to_json();
        self.with(|s| {
            s.terminals.insert(terminal.address.clone(), value.clone());
            s.emit(&terminal.address, "created", value);
        });
    }

    /// Sets a terminal's reported status; `None` clears it (the agent exited to the shell).
    pub fn set_status(&self, address: &str, status: Option<(&str, &str)>) {
        let status = status.map_or(
            Value::Null,
            |(app, state)| json!({"app": app, "state": state}),
        );
        self.with(|s| s.set_status(address, status));
    }

    /// Another program comes to a terminal's foreground (emits `foreground`, as herdr-core does
    /// with the new foreground for data).
    pub fn set_foreground(&self, address: &str, pid: i64, argv: &[&str]) {
        let name = argv
            .first()
            .and_then(|program| Path::new(program).file_name())
            .map_or(String::new(), |name| name.to_string_lossy().into_owned());
        self.with(|s| {
            let Some(t) = s.terminals.get_mut(address) else {
                return;
            };
            let foreground = json!({"pid": pid, "name": name, "argv": argv, "cwd": t["cwd"]});
            t["foreground"] = foreground.clone();
            s.emit(address, "foreground", foreground);
        });
    }

    /// The program exits (status cleared, then `finished`).
    pub fn finish(&self, address: &str) {
        self.with(|s| s.finish(address, "exited", json!(0)));
    }

    /// Removes a terminal (emits `removed`).
    pub fn remove(&self, address: &str) {
        self.with(|s| {
            if s.terminals.remove(address).is_some() {
                s.emit(address, "removed", json!({}));
            }
        });
    }

    /// Replaces a terminal's labels (emits `labels`).
    pub fn set_label(&self, address: &str, key: &str, value: &str) {
        self.with(|s| {
            let Some(t) = s.terminals.get_mut(address) else {
                return;
            };
            t["labels"][key] = json!(value);
            let labels = t["labels"].clone();
            s.emit(address, "labels", json!({"labels": labels}));
        });
    }

    /// Writes a document (emits `doc` to its subscribers).
    pub fn set_doc(&self, name: &str, value: Value) {
        self.with(|s| {
            let version = s.docs.get(name).map_or(0, |(_, v)| *v) + 1;
            s.docs.insert(name.into(), (value, version));
            s.emit_doc(name);
        });
    }

    pub fn set_screen(&self, address: &str, text: &str) {
        self.with(|s| {
            s.screens.insert(address.into(), text.into());
        });
    }

    /// Makes an agent command "installed", started as `behavior`.
    pub fn install_agent(&self, command: &str, behavior: FakeAgent) {
        self.with(|s| {
            s.agents.insert(command.into(), behavior);
        });
    }

    /// Tells every subscriber it missed events.
    pub fn send_missed(&self) {
        self.with(|s| {
            let line =
                json!({"jsonrpc": "2.0", "method": "missed", "params": {"seq": s.seq}}).to_string();
            s.subscribers
                .retain(|sub| sub.tx.send(Some(line.clone())).is_ok());
        });
    }

    /// Requests received so far, oldest first.
    pub fn requests(&self) -> Vec<(String, Value)> {
        self.read(|s| s.requests.clone())
    }

    /// Methods called so far, oldest first.
    pub fn methods(&self) -> Vec<String> {
        self.read(|s| s.requests.iter().map(|(m, _)| m.clone()).collect())
    }

    /// The params of every call of `method`.
    pub fn calls(&self, method: &str) -> Vec<Value> {
        self.read(|s| {
            s.requests
                .iter()
                .filter(|(m, _)| m == method)
                .map(|(_, p)| p.clone())
                .collect()
        })
    }

    pub fn terminal(&self, address: &str) -> Option<Value> {
        self.read(|s| s.terminals.get(address).cloned())
    }

    pub fn addresses(&self) -> BTreeSet<String> {
        self.read(|s| s.terminals.keys().cloned().collect())
    }

    /// Open subscriptions to every terminal.
    pub fn subscribers(&self) -> usize {
        self.read(|s| {
            s.subscribers.retain(|sub| !sub.tx.is_closed());
            s.subscribers
                .iter()
                .filter(|sub| sub.filter.terminal.is_none() && sub.filter.docs.is_empty())
                .count()
        })
    }

    /// Waits until `pred` holds, re-checking after every change; panics after 10 s.
    pub async fn wait_until(&self, what: &str, pred: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let changed = self.changed.notified();
            if pred(self) {
                return;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                assert!(pred(self), "timed out waiting for {what}");
                return;
            }
        }
    }
}

async fn accept_loop(listener: UnixListener, state: Arc<Mutex<State>>, changed: Arc<Notify>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(serve(stream, state.clone(), changed.clone()));
    }
}

async fn serve(stream: UnixStream, state: Arc<Mutex<State>>, changed: Arc<Notify>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let Ok(Line::Complete(line)) = read_line(&mut reader, 1 << 20).await else {
            return;
        };
        let Ok(request) = serde_json::from_slice::<Value>(&line) else {
            return;
        };
        let id = request["id"].clone();
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let params = request["params"].clone();
        if method == "events.subscribe" {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let result = {
                let mut s = state.lock().expect("fake state");
                s.requests.push((method.clone(), params.clone()));
                let filter = Filter {
                    terminal: params["terminal"].as_str().map(str::to_owned),
                    docs: params["docs"]
                        .as_array()
                        .map(|d| {
                            d.iter()
                                .filter_map(|n| n.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                let terminals: Vec<Value> = s
                    .terminals
                    .iter()
                    .filter(|(a, t)| filter.wants_terminal(a) && t["state"] == "live")
                    .map(|(_, t)| t.clone())
                    .collect();
                s.subscribers.push(Subscriber { filter, tx });
                json!({"seq": s.seq, "terminals": terminals, "channel": null})
            };
            changed.notify_waiters();
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            if write_line(&mut write, &reply.to_string()).await.is_err() {
                return;
            }
            while let Some(Some(line)) = rx.recv().await {
                if write_line(&mut write, &line).await.is_err() {
                    return;
                }
            }
            return;
        }
        let outcome = handle(&state, &method, &params).await;
        changed.notify_waiters();
        let reply = match outcome {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((kind, message)) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32000, "message": message, "data": {"kind": kind}}}),
        };
        if write_line(&mut write, &reply.to_string()).await.is_err() {
            return;
        }
    }
}

async fn write_line(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    line: &str,
) -> std::io::Result<()> {
    write.write_all(line.as_bytes()).await?;
    write.write_all(b"\n").await?;
    write.flush().await
}

type Outcome = Result<Value, (&'static str, String)>;

fn not_found(address: &str) -> (&'static str, String) {
    ("not_found", format!("no terminal \"{address}\""))
}

async fn handle(state: &Arc<Mutex<State>>, method: &str, params: &Value) -> Outcome {
    let address = params["terminal"].as_str().unwrap_or_default().to_owned();
    let mut s = state.lock().expect("fake state");
    s.requests.push((method.to_owned(), params.clone()));
    match method {
        "hello" => Ok(
            json!({"generation": 1, "version": s.version, "framed": false,
                             "core": {"id": "fake", "name": "fake"}, "methods": [], "features": []}),
        ),
        "terminal.list" => {
            let terminals: Vec<Value> = s
                .terminals
                .values()
                .filter(|t| t["state"] == "live")
                .cloned()
                .collect();
            Ok(json!({"terminals": terminals, "hidden_finished": 0, "machines": []}))
        }
        "terminal.get" => s
            .terminals
            .get(&address)
            .cloned()
            .ok_or_else(|| not_found(&address)),
        "terminal.read" => {
            if !s.terminals.contains_key(&address) {
                return Err(not_found(&address));
            }
            let text = s.screens.get(&address).cloned().unwrap_or_default();
            Ok(json!({"text": text, "complete": true, "how": "screen"}))
        }
        "terminal.send" | "terminal.keys" => {
            let t = s
                .terminals
                .get(&address)
                .ok_or_else(|| not_found(&address))?;
            if t["state"] == "finished" {
                return Err(("finished", format!("{address} has finished")));
            }
            let status = t["status"]["state"].as_str().unwrap_or_default().to_owned();
            if method == "terminal.send" {
                if status == "blocked" && params["force"] != json!(true) {
                    return Err(("blocked", format!("{address} is blocked")));
                }
                if let Some(wanted) = params["if"].as_str()
                    && wanted != status
                {
                    return Err(("status_mismatch", format!("{address} is not {wanted}")));
                }
                Ok(json!({"turn": 0, "status": status, "started": null}))
            } else {
                for key in params["keys"].as_array().into_iter().flatten() {
                    let key = key.as_str().unwrap_or_default();
                    if key == "bs" || key == "C-c" {
                        return Err(("invalid_params", format!("unknown key {key:?}")));
                    }
                }
                Ok(json!({"turn": 0, "status": status}))
            }
        }
        "terminal.kill" => {
            if !s.terminals.contains_key(&address) {
                return Err(not_found(&address));
            }
            s.finish(&address, "killed", Value::Null);
            Ok(s.terminals[&address].clone())
        }
        "machine.exec" => {
            // The bridge checks an agent is installed with `command -v` in a login shell; the
            // command is the last argument.
            let argv: Vec<&str> = params["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let installed = argv.last().is_some_and(|c| s.agents.contains_key(*c));
            Ok(
                json!({"code": if installed { 0 } else { 1 }, "stdout": "", "stderr": "",
                      "ms": 1, "signal": null, "timed_out": false}),
            )
        }
        "doc.get" => {
            let name = params["name"].as_str().unwrap_or_default();
            let (value, version) = s.docs.get(name).cloned().unwrap_or((Value::Null, 0));
            Ok(json!({"value": value, "version": version}))
        }
        "terminal.run" => {
            s.next_id += 1;
            let address = format!("t{}", s.next_id);
            let argv: Vec<String> = params["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect();
            let behavior = argv.iter().find_map(|a| s.agents.get(a).copied());
            let terminal = json!({
                "address": address, "argv": argv, "cwd": params["cwd"].as_str().unwrap_or("/"),
                "labels": params["labels"].clone(), "state": "live", "name": null, "title": "",
                "status": null, "reported": false, "parent": null, "turn": 0, "created_ms": 0,
                "screen": "exact", "cols": 200, "rows": 120, "keep": params["keep"].clone(),
                "foreground": {"pid": 5000 + s.next_id, "name": "zsh", "argv": ["zsh"], "cwd": "/"},
            });
            s.terminals.insert(address.clone(), terminal.clone());
            s.emit(&address, "created", terminal.clone());
            if let Some(behavior) = behavior {
                let app = argv
                    .iter()
                    .find(|a| s.agents.contains_key(*a))
                    .cloned()
                    .unwrap_or_default();
                let app = if app == "claude" {
                    "claude-code".into()
                } else {
                    app
                };
                let state = state.clone();
                let address = address.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let status = match behavior {
                        FakeAgent::Ready => json!({"app": app, "state": "idle"}),
                        FakeAgent::Blocked => json!({"app": app, "state": "blocked"}),
                        FakeAgent::Silent => return,
                    };
                    state
                        .lock()
                        .expect("fake state")
                        .set_status(&address, status);
                });
            }
            Ok(terminal)
        }
        _ => Err(("method_not_found", format!("unknown method {method}"))),
    }
}
