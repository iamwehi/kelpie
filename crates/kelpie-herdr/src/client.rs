//! Request/response calls and subscriptions over herdr's socket.
//!
//! herdr serves exactly one request per connection (`docs/VERIFY.md` §1.1), so every call opens a
//! fresh connection; a semaphore bounds how many are in flight. A subscription keeps its connection
//! open and streams events until herdr closes it.

use std::{path::PathBuf, sync::Arc, time::Duration};

use serde::Serialize;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Semaphore,
    time::timeout,
};

use crate::{
    generated::{
        request::{
            AgentPromptParams, AgentStartParams, AgentTarget, EventsSubscribeParams,
            PaneListParams, PaneProcessInfoParams, PaneReadParams, PaneSendInputParams, PaneTarget,
            ReadFormat, ReadSource, Subscription, TabCreateParams, TabTarget, WorkspaceCloseParams,
            WorkspaceCreateParams,
        },
        success_response::{
            AgentInfo, PaneInfo, PaneProcessInfo, PaneReadResult, ResponseResult, SessionSnapshot,
            WorkspaceInfo,
        },
    },
    line::{Line, LineError, read_line},
    wire::{Event, HerdrError, Inbound, WireError, parse_line},
};

/// Maximum size of one response line (a snapshot of a large session can be big).
const MAX_RESPONSE_LINE: usize = 16 * 1024 * 1024;
const MAX_EVENT_LINE: usize = 1024 * 1024;
/// Request id used on every connection (one request per connection).
const REQUEST_ID: &str = "kelpie";

/// Errors from a request/response call.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// Could not connect to the socket.
    #[error("cannot connect to herdr at {path}: {source}")]
    Connect {
        path: PathBuf,
        source: std::io::Error,
    },
    /// I/O failure after connecting.
    #[error("i/o error talking to herdr: {0}")]
    Io(#[from] std::io::Error),
    /// No answer within the deadline.
    #[error("herdr did not answer within {0:?}")]
    Timeout(Duration),
    /// The connection closed before a response arrived.
    #[error("herdr closed the connection without answering")]
    Closed,
    /// A line could not be read.
    #[error(transparent)]
    Line(#[from] LineError),
    /// The response could not be parsed.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// herdr answered with an error.
    #[error(transparent)]
    Herdr(#[from] HerdrError),
    /// herdr answered with a result of an unexpected type.
    #[error("unexpected result type for {method}")]
    UnexpectedResult { method: &'static str },
}

/// Server identity returned by `ping`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pong {
    /// herdr version, e.g. `0.9.5`.
    pub version: String,
    /// Internal binary-protocol number.
    pub protocol: u32,
}

/// Where a new workspace or tab put its first pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub workspace_id: String,
    pub tab_id: String,
    /// The root pane, a shell in the requested directory.
    pub pane_id: String,
}

#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
    in_flight: Arc<Semaphore>,
    timeout: Duration,
}

impl Client {
    pub const DEFAULT_CONCURRENCY: usize = 8;
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            in_flight: Arc::new(Semaphore::new(Self::DEFAULT_CONCURRENCY)),
            timeout: Self::DEFAULT_TIMEOUT,
        }
    }

    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    /// Calls `method` with `params` and returns herdr's result.
    pub async fn call<P: Serialize>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<ResponseResult, CallError> {
        let _permit = self
            .in_flight
            .acquire()
            .await
            .expect("semaphore is never closed");
        timeout(self.timeout, self.call_inner(method, params))
            .await
            .map_err(|_| CallError::Timeout(self.timeout))?
    }

    async fn call_inner<P: Serialize>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<ResponseResult, CallError> {
        let (mut reader, mut writer) = self.connect().await?;
        write_request(&mut writer, method, params).await?;
        match read_line(&mut reader, MAX_RESPONSE_LINE).await? {
            Line::Eof => Err(CallError::Closed),
            Line::Complete(line) => match parse_line(&line)? {
                Inbound::Response { outcome, .. } => Ok(*outcome?),
                Inbound::Event(_) => Err(WireError::Shape("event on a request connection").into()),
            },
        }
    }

    async fn connect(&self) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf), CallError> {
        let stream =
            UnixStream::connect(&self.socket)
                .await
                .map_err(|source| CallError::Connect {
                    path: self.socket.clone(),
                    source,
                })?;
        let (read, write) = stream.into_split();
        Ok((BufReader::new(read), write))
    }

    /// `ping`: server version and protocol.
    pub async fn ping(&self) -> Result<Pong, CallError> {
        match self.call("ping", &serde_json::json!({})).await? {
            ResponseResult::Pong {
                version, protocol, ..
            } => Ok(Pong { version, protocol }),
            _ => Err(CallError::UnexpectedResult { method: "ping" }),
        }
    }

    /// `session.snapshot`: full state of the session.
    pub async fn snapshot(&self) -> Result<SessionSnapshot, CallError> {
        match self
            .call("session.snapshot", &serde_json::json!({}))
            .await?
        {
            ResponseResult::SessionSnapshot { snapshot } => Ok(snapshot),
            _ => Err(CallError::UnexpectedResult {
                method: "session.snapshot",
            }),
        }
    }

    /// `pane.get`: current state of one pane.
    pub async fn pane_get(&self, pane_id: &str) -> Result<PaneInfo, CallError> {
        let params = PaneTarget {
            pane_id: pane_id.to_owned(),
        };
        match self.call("pane.get", &params).await? {
            ResponseResult::PaneInfo { pane } => Ok(pane),
            _ => Err(CallError::UnexpectedResult { method: "pane.get" }),
        }
    }

    /// `pane.read`: plain text of the visible screen, or of the last `lines` lines of history.
    ///
    /// Reading history from an idle full-screen agent makes herdr scroll it (`docs/VERIFY.md`
    /// §1.5), so history is only read when asked for.
    pub async fn pane_read(
        &self,
        pane_id: &str,
        history_lines: Option<u32>,
    ) -> Result<PaneReadResult, CallError> {
        let params = PaneReadParams {
            pane_id: pane_id.to_owned(),
            source: if history_lines.is_some() {
                ReadSource::Recent
            } else {
                ReadSource::Visible
            },
            lines: history_lines,
            format: ReadFormat::Text,
            strip_ansi: true,
        };
        match self.call("pane.read", &params).await? {
            ResponseResult::PaneRead { read } => Ok(read),
            _ => Err(CallError::UnexpectedResult {
                method: "pane.read",
            }),
        }
    }

    /// `pane.send_input`: pastes `text` (bracketed if the program enabled it), then sends `keys`.
    pub async fn pane_send_input(
        &self,
        pane_id: &str,
        text: Option<String>,
        keys: Vec<String>,
    ) -> Result<(), CallError> {
        let params = PaneSendInputParams {
            pane_id: pane_id.to_owned(),
            text,
            keys,
        };
        match self.call("pane.send_input", &params).await? {
            ResponseResult::Ok => Ok(()),
            _ => Err(CallError::UnexpectedResult {
                method: "pane.send_input",
            }),
        }
    }

    /// `workspace.create` without taking focus: a new workspace whose root pane is a shell in
    /// `cwd`.
    pub async fn workspace_create(&self, cwd: &str, label: &str) -> Result<Created, CallError> {
        let params = WorkspaceCreateParams {
            cwd: Some(cwd.to_owned()),
            label: Some(label.to_owned()),
            ..Default::default()
        };
        match self.call("workspace.create", &params).await? {
            ResponseResult::WorkspaceCreated { root_pane, tab, .. } => Ok(Created {
                workspace_id: tab.workspace_id,
                tab_id: tab.tab_id,
                pane_id: root_pane.pane_id,
            }),
            _ => Err(CallError::UnexpectedResult {
                method: "workspace.create",
            }),
        }
    }

    /// `tab.create` in `workspace_id` without taking focus.
    pub async fn tab_create(
        &self,
        workspace_id: &str,
        cwd: &str,
        label: &str,
    ) -> Result<Created, CallError> {
        let params = TabCreateParams {
            cwd: Some(cwd.to_owned()),
            env: Default::default(),
            focus: false,
            label: Some(label.to_owned()),
            workspace_id: Some(workspace_id.to_owned()),
        };
        match self.call("tab.create", &params).await? {
            ResponseResult::TabCreated { root_pane, tab } => Ok(Created {
                workspace_id: tab.workspace_id,
                tab_id: tab.tab_id,
                pane_id: root_pane.pane_id,
            }),
            _ => Err(CallError::UnexpectedResult {
                method: "tab.create",
            }),
        }
    }

    /// `workspace.close`.
    pub async fn workspace_close(&self, workspace_id: &str) -> Result<(), CallError> {
        let params = WorkspaceCloseParams {
            close_group: None,
            workspace_id: workspace_id.to_owned(),
        };
        self.expect_ok("workspace.close", &params).await
    }

    /// `tab.close`.
    pub async fn tab_close(&self, tab_id: &str) -> Result<(), CallError> {
        let params = TabTarget {
            tab_id: tab_id.to_owned(),
        };
        self.expect_ok("tab.close", &params).await
    }

    /// `pane.close`.
    pub async fn pane_close(&self, pane_id: &str) -> Result<(), CallError> {
        let params = PaneTarget {
            pane_id: pane_id.to_owned(),
        };
        self.expect_ok("pane.close", &params).await
    }

    /// `workspace.list`.
    pub async fn workspace_list(&self) -> Result<Vec<WorkspaceInfo>, CallError> {
        match self.call("workspace.list", &serde_json::json!({})).await? {
            ResponseResult::WorkspaceList { workspaces } => Ok(workspaces),
            _ => Err(CallError::UnexpectedResult {
                method: "workspace.list",
            }),
        }
    }

    /// `pane.list` across all workspaces.
    pub async fn pane_list(&self) -> Result<Vec<PaneInfo>, CallError> {
        let params = PaneListParams { workspace_id: None };
        match self.call("pane.list", &params).await? {
            ResponseResult::PaneList { panes } => Ok(panes),
            _ => Err(CallError::UnexpectedResult {
                method: "pane.list",
            }),
        }
    }

    /// `pane.process_info`: the shell and the foreground processes of a pane.
    pub async fn pane_process_info(&self, pane_id: &str) -> Result<PaneProcessInfo, CallError> {
        let params = PaneProcessInfoParams {
            pane_id: Some(pane_id.to_owned()),
        };
        match self.call("pane.process_info", &params).await? {
            ResponseResult::PaneProcessInfo { process_info } => Ok(process_info),
            _ => Err(CallError::UnexpectedResult {
                method: "pane.process_info",
            }),
        }
    }

    /// `agent.start`: types the launch command of a supported agent `kind` into the shell of
    /// `pane_id` and names the agent. herdr answers at once; readiness is the caller's to wait
    /// for (see [`crate::launch`]).
    pub async fn agent_start(
        &self,
        name: &str,
        kind: &str,
        args: &[String],
        pane_id: &str,
        startup_timeout: Duration,
    ) -> Result<AgentInfo, CallError> {
        let params = AgentStartParams {
            args: args.to_vec(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            pane_id: pane_id.to_owned(),
            timeout_ms: Some(startup_timeout.as_millis().try_into().unwrap_or(u64::MAX)),
        };
        match self.call("agent.start", &params).await? {
            ResponseResult::AgentStarted { agent, .. } => Ok(agent),
            _ => Err(CallError::UnexpectedResult {
                method: "agent.start",
            }),
        }
    }

    /// `agent.get` by agent name or pane id.
    pub async fn agent_get(&self, target: &str) -> Result<AgentInfo, CallError> {
        let params = AgentTarget {
            target: target.to_owned(),
        };
        match self.call("agent.get", &params).await? {
            ResponseResult::AgentInfo { agent } => Ok(agent),
            _ => Err(CallError::UnexpectedResult {
                method: "agent.get",
            }),
        }
    }

    /// `agent.prompt` without waiting: submits `text` to a ready agent.
    pub async fn agent_prompt(&self, target: &str, text: &str) -> Result<(), CallError> {
        let params = AgentPromptParams {
            target: target.to_owned(),
            text: text.to_owned(),
            wait: None,
        };
        match self.call("agent.prompt", &params).await? {
            ResponseResult::AgentPrompted { .. } => Ok(()),
            _ => Err(CallError::UnexpectedResult {
                method: "agent.prompt",
            }),
        }
    }

    async fn expect_ok<P: Serialize>(
        &self,
        method: &'static str,
        params: &P,
    ) -> Result<(), CallError> {
        match self.call(method, params).await? {
            ResponseResult::Ok => Ok(()),
            _ => Err(CallError::UnexpectedResult { method }),
        }
    }

    /// `events.subscribe`: opens a subscription and waits for herdr's acknowledgement.
    ///
    /// The subscription does not count against the request concurrency limit.
    pub async fn subscribe(
        &self,
        subscriptions: Vec<Subscription>,
    ) -> Result<EventStream, CallError> {
        let (mut reader, mut writer) = self.connect().await?;
        let params = EventsSubscribeParams { subscriptions };
        let ack = async {
            write_request(&mut writer, "events.subscribe", &params).await?;
            match read_line(&mut reader, MAX_RESPONSE_LINE).await? {
                Line::Eof => Err(CallError::Closed),
                Line::Complete(line) => match parse_line(&line)? {
                    Inbound::Response { outcome, .. } => match *outcome? {
                        ResponseResult::SubscriptionStarted => Ok(()),
                        _ => Err(CallError::UnexpectedResult {
                            method: "events.subscribe",
                        }),
                    },
                    Inbound::Event(_) => {
                        Err(WireError::Shape("event before subscription ack").into())
                    }
                },
            }
        };
        timeout(self.timeout, ack)
            .await
            .map_err(|_| CallError::Timeout(self.timeout))??;
        Ok(EventStream {
            reader,
            _writer: writer,
        })
    }
}

async fn write_request<P: Serialize>(
    writer: &mut OwnedWriteHalf,
    method: &str,
    params: &P,
) -> Result<(), CallError> {
    #[derive(Serialize)]
    struct Request<'a, P> {
        id: &'a str,
        method: &'a str,
        params: &'a P,
    }
    let mut line = serde_json::to_vec(&Request {
        id: REQUEST_ID,
        method,
        params,
    })
    .expect("request serializes");
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

/// Why a subscription stream ended.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    /// herdr dropped events for this subscriber; state must be rebuilt from a snapshot.
    #[error("herdr dropped events (events_lost)")]
    EventsLost,
    /// herdr closed the connection.
    #[error("herdr closed the subscription")]
    Closed,
    /// herdr sent an error other than `events_lost`.
    #[error(transparent)]
    Herdr(HerdrError),
    /// I/O or framing failure.
    #[error("subscription read failed: {0}")]
    Read(#[from] LineError),
    /// An unparseable line.
    #[error(transparent)]
    Wire(#[from] WireError),
}

/// Events of one subscription, in herdr's order.
#[derive(Debug)]
pub struct EventStream {
    reader: BufReader<OwnedReadHalf>,
    // herdr ties the subscription to the connection; keep our half open.
    _writer: OwnedWriteHalf,
}

impl EventStream {
    /// Waits for the next event. After an error the stream is finished.
    pub async fn next(&mut self) -> Result<Event, StreamError> {
        let line = match read_line(&mut self.reader, MAX_EVENT_LINE).await {
            Ok(Line::Complete(line)) => line,
            Ok(Line::Eof) => return Err(StreamError::Closed),
            Err(e) => return Err(e.into()),
        };
        match parse_line(&line)? {
            Inbound::Event(event) => Ok(event),
            Inbound::Response {
                outcome: Err(e), ..
            } if e.code == HerdrError::EVENTS_LOST => Err(StreamError::EventsLost),
            Inbound::Response {
                outcome: Err(e), ..
            } => Err(StreamError::Herdr(e)),
            Inbound::Response { outcome: Ok(_), .. } => {
                Err(WireError::Shape("result on a subscription stream").into())
            }
        }
    }
}
