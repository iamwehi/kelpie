//! JSON-RPC calls and subscriptions over herdr-core's socket.
//!
//! Each call opens its own connection, like the herdr client; a semaphore bounds how many are in
//! flight. A subscription keeps its connection, which then carries only notifications.

use std::{path::PathBuf, sync::Arc, time::Duration};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Semaphore,
    time::timeout,
};

use super::types::{
    DocValue, Hello, Notification, ReadResult, RunParams, SubscribeParams, Subscribed, Terminal,
    TerminalEvent,
};
use crate::line::{Line, LineError, read_line};

const MAX_RESPONSE_LINE: usize = 16 * 1024 * 1024;
const MAX_EVENT_LINE: usize = 4 * 1024 * 1024;

/// Errors from a call.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("cannot connect to herdr-core at {path}: {source}")]
    Connect {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("i/o error talking to herdr-core: {0}")]
    Io(#[from] std::io::Error),
    #[error("herdr-core did not answer within {0:?}")]
    Timeout(Duration),
    #[error("herdr-core closed the connection without answering")]
    Closed,
    #[error(transparent)]
    Line(#[from] LineError),
    #[error("unexpected answer from herdr-core to {method}: {source}")]
    Shape {
        method: String,
        source: serde_json::Error,
    },
    /// herdr-core refused: `kind` is its stable error kind (`not_found`, `finished`, ...).
    #[error("herdr-core: {message}")]
    Refused { kind: String, message: String },
}

impl CallError {
    /// herdr-core's error kind, if it refused.
    pub fn kind(&self) -> Option<&str> {
        match self {
            Self::Refused { kind, .. } => Some(kind),
            _ => None,
        }
    }

    /// The core could not be reached (as opposed to refusing).
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Connect { .. } | Self::Timeout(_) | Self::Closed)
    }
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
    /// `terminal.send` and `terminal.keys` wait for a person's unsent draft (up to 60 s since
    /// their last key) and for a quiet moment.
    pub const DELIVERY_TIMEOUT: Duration = Duration::from_secs(90);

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

    /// Calls `method` and decodes its result.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, CallError> {
        self.call_within(self.timeout, method, params).await
    }

    async fn call_within<P: Serialize, R: DeserializeOwned>(
        &self,
        deadline: Duration,
        method: &str,
        params: &P,
    ) -> Result<R, CallError> {
        let _permit = self
            .in_flight
            .acquire()
            .await
            .expect("semaphore is never closed");
        let result = timeout(deadline, async {
            let (mut reader, mut writer) = self.connect().await?;
            write_request(&mut writer, method, params).await?;
            read_response(&mut reader, method).await
        })
        .await
        .map_err(|_| CallError::Timeout(deadline))??;
        decode(method, result)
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

    /// `hello`: the core's protocol generation and version.
    pub async fn hello(&self) -> Result<Hello, CallError> {
        self.call("hello", &json!({ "generation": super::GENERATION }))
            .await
    }

    /// `terminal.get`.
    pub async fn get(&self, terminal: &str) -> Result<Terminal, CallError> {
        self.call("terminal.get", &json!({ "terminal": terminal }))
            .await
    }

    /// `terminal.list` (live terminals here and on connected machines).
    pub async fn list(&self) -> Result<Vec<Terminal>, CallError> {
        #[derive(serde::Deserialize)]
        struct Listed {
            terminals: Vec<Terminal>,
        }
        let listed: Listed = self.call("terminal.list", &json!({})).await?;
        Ok(listed.terminals)
    }

    /// `terminal.read`: the screen, plus `lines` of history above it.
    pub async fn read(&self, terminal: &str, lines: Option<u32>) -> Result<ReadResult, CallError> {
        self.call(
            "terminal.read",
            &json!({ "terminal": terminal, "lines": lines.unwrap_or(0) }),
        )
        .await
    }

    /// `terminal.send`: pastes `text` and presses Enter once a person's draft is sent and the
    /// terminal is quiet. `force` types even into a blocked program.
    pub async fn send(&self, terminal: &str, text: &str, force: bool) -> Result<(), CallError> {
        let _: Value = self
            .call_within(
                Self::DELIVERY_TIMEOUT,
                "terminal.send",
                &json!({ "terminal": terminal, "text": text, "force": force }),
            )
            .await?;
        Ok(())
    }

    /// `terminal.send`, only if the program's status is exactly `status`.
    pub async fn send_if(&self, terminal: &str, text: &str, status: &str) -> Result<(), CallError> {
        let _: Value = self
            .call_within(
                Self::DELIVERY_TIMEOUT,
                "terminal.send",
                &json!({ "terminal": terminal, "text": text, "if": status }),
            )
            .await?;
        Ok(())
    }

    /// `terminal.keys`: presses named keys (`enter`, `esc`, `ctrl+c`, `a`, ...).
    pub async fn keys(&self, terminal: &str, keys: &[String]) -> Result<(), CallError> {
        let _: Value = self
            .call_within(
                Self::DELIVERY_TIMEOUT,
                "terminal.keys",
                &json!({ "terminal": terminal, "keys": keys }),
            )
            .await?;
        Ok(())
    }

    /// `terminal.kill`: ends the program (hangup, then terminate, then kill).
    pub async fn kill(&self, terminal: &str) -> Result<Terminal, CallError> {
        self.call("terminal.kill", &json!({ "terminal": terminal }))
            .await
    }

    /// `terminal.run`: starts a program in a new terminal; answers once it runs.
    pub async fn run(&self, params: &RunParams) -> Result<Terminal, CallError> {
        self.call_within(Duration::from_secs(30), "terminal.run", params)
            .await
    }

    /// `machine.exec` here: runs `argv` without a terminal and returns its exit code (`None` when
    /// a signal ended it or it timed out).
    pub async fn exec(
        &self,
        argv: &[String],
        deadline: Duration,
    ) -> Result<Option<i32>, CallError> {
        #[derive(serde::Deserialize)]
        struct Executed {
            code: Option<i32>,
            #[serde(default)]
            timed_out: bool,
        }
        let secs = deadline.as_secs_f64();
        let executed: Executed = self
            .call_within(
                deadline + Duration::from_secs(5),
                "machine.exec",
                &json!({ "argv": argv, "timeout": secs }),
            )
            .await?;
        Ok(executed.code.filter(|_| !executed.timed_out))
    }

    /// `doc.get`.
    pub async fn doc_get(&self, name: &str) -> Result<DocValue, CallError> {
        self.call("doc.get", &json!({ "name": name })).await
    }

    /// `events.subscribe`: the matching terminals now, and a stream of what changes after.
    ///
    /// The subscription does not count against the call concurrency limit.
    pub async fn subscribe(
        &self,
        params: &SubscribeParams,
    ) -> Result<(Subscribed, EventStream), CallError> {
        let (mut reader, mut writer) = self.connect().await?;
        let ack = async {
            write_request(&mut writer, "events.subscribe", params).await?;
            read_response(&mut reader, "events.subscribe").await
        };
        let result = timeout(self.timeout, ack)
            .await
            .map_err(|_| CallError::Timeout(self.timeout))??;
        let subscribed = decode("events.subscribe", result)?;
        Ok((
            subscribed,
            EventStream {
                reader,
                _writer: writer,
            },
        ))
    }
}

async fn write_request<P: Serialize>(
    writer: &mut OwnedWriteHalf,
    method: &str,
    params: &P,
) -> Result<(), CallError> {
    #[derive(Serialize)]
    struct Request<'a, P> {
        jsonrpc: &'static str,
        id: u32,
        method: &'a str,
        params: &'a P,
    }
    let mut line = serde_json::to_vec(&Request {
        jsonrpc: "2.0",
        id: 1,
        method,
        params,
    })
    .expect("request serializes");
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads lines until the response (skipping any notification that might precede it).
async fn read_response(
    reader: &mut BufReader<OwnedReadHalf>,
    method: &str,
) -> Result<Value, CallError> {
    loop {
        let line = match read_line(reader, MAX_RESPONSE_LINE).await? {
            Line::Eof => return Err(CallError::Closed),
            Line::Complete(line) => line,
        };
        let message: Value = serde_json::from_slice(&line).map_err(|source| CallError::Shape {
            method: method.to_owned(),
            source,
        })?;
        if message.get("id").is_none_or(Value::is_null) && message.get("method").is_some() {
            continue;
        }
        if let Some(error) = message.get("error") {
            let (kind, message) = refusal(error);
            return Err(CallError::Refused { kind, message });
        }
        return Ok(message.get("result").cloned().unwrap_or(Value::Null));
    }
}

/// herdr-core's error kind and message.
fn refusal(error: &Value) -> (String, String) {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("error")
        .to_owned();
    let kind = error
        .pointer("/data/kind")
        .and_then(Value::as_str)
        .map_or_else(|| message.clone(), str::to_owned);
    (kind, message)
}

fn decode<R: DeserializeOwned>(method: &str, result: Value) -> Result<R, CallError> {
    serde_json::from_value(result).map_err(|source| CallError::Shape {
        method: method.to_owned(),
        source,
    })
}

/// Why a subscription ended.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("herdr-core closed the subscription")]
    Closed,
    #[error("subscription read failed: {0}")]
    Read(#[from] LineError),
    #[error("unreadable notification from herdr-core: {0}")]
    Shape(#[from] serde_json::Error),
    #[error("herdr-core: {message}")]
    Refused { kind: String, message: String },
}

/// The notifications of one subscription, in the core's order.
#[derive(Debug)]
pub struct EventStream {
    reader: BufReader<OwnedReadHalf>,
    // The subscription lives as long as the connection; keep our half open.
    _writer: OwnedWriteHalf,
}

impl EventStream {
    /// Waits for the next notification. After an error the stream is finished.
    pub async fn next(&mut self) -> Result<Notification, StreamError> {
        loop {
            let line = match read_line(&mut self.reader, MAX_EVENT_LINE).await? {
                Line::Complete(line) => line,
                Line::Eof => return Err(StreamError::Closed),
            };
            let message: Value = serde_json::from_slice(&line)?;
            if let Some(error) = message.get("error") {
                let (kind, message) = refusal(error);
                return Err(StreamError::Refused { kind, message });
            }
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            match message.get("method").and_then(Value::as_str) {
                Some("event") => {
                    let event: TerminalEvent = serde_json::from_value(params)?;
                    return Ok(Notification::Event(event));
                }
                Some("heartbeat") => return Ok(Notification::Heartbeat),
                Some("missed") => return Ok(Notification::Missed),
                // Something newer cores send that this client does not know: skip it.
                _ => {}
            }
        }
    }
}
