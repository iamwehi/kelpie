//! The parts of herdr-core's API the bridge uses (see `hc schema`). Fields the bridge does not
//! need are ignored, and missing optional ones default, so newer cores keep working.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One terminal's facts, live or finished.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminal {
    /// `t7`, or `machine/t7` for a terminal of a connected machine.
    pub address: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    /// `live` or `finished`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub title: String,
    /// The program's own report (OSC 7501); `None` if it never said, or after it exited.
    #[serde(default)]
    pub status: Option<Status>,
    /// What runs in it now (`None` once finished).
    #[serde(default)]
    pub foreground: Option<Foreground>,
    /// The terminal that started it.
    #[serde(default)]
    pub parent: Option<String>,
    /// When it started (Unix milliseconds).
    #[serde(default)]
    pub created_ms: u64,
}

impl Terminal {
    pub fn is_live(&self) -> bool {
        self.state != "finished"
    }
}

/// A program's status record. The words are the program's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// `idle`, `working`, `done`, `blocked` or `error`.
    pub state: String,
    /// The program reporting, e.g. `claude-code`.
    #[serde(default)]
    pub app: Option<String>,
    /// Why it is blocked: `permission`, `question` or `auth`.
    #[serde(default)]
    pub kind: Option<String>,
}

/// The foreground process group of a terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Foreground {
    /// The group's leader.
    pub pid: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
}

/// `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Hello {
    pub generation: u32,
    pub version: String,
}

/// `terminal.read`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadResult {
    pub text: String,
    /// False when part of what was asked for may be missing.
    #[serde(default = "yes")]
    pub complete: bool,
}

fn yes() -> bool {
    true
}

/// `doc.get`: an opaque JSON document and its version (zero when never written).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DocValue {
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub version: u64,
}

/// What `events.subscribe` should report. Empty: every terminal.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SubscribeParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
    /// Documents by name; naming any narrows the subscription to them (and `terminal`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<String>,
}

/// The snapshot that starts a subscription.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Subscribed {
    /// Events after this sequence number follow.
    pub seq: u64,
    #[serde(default)]
    pub terminals: Vec<Terminal>,
}

/// A fact change: `created`, `status`, `finished`, `removed`, `labels`, `doc`, ...
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TerminalEvent {
    #[serde(default)]
    pub seq: u64,
    /// The terminal it is about; `None` for documents.
    #[serde(default)]
    pub terminal: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    /// The changed facts; their shape depends on `kind`.
    #[serde(default)]
    pub data: Value,
}

/// One message on a subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum Notification {
    Event(TerminalEvent),
    /// Sent every 15 s.
    Heartbeat,
    /// The subscriber fell behind; what it knows must be rebuilt.
    Missed,
}

/// `terminal.run`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RunParams {
    pub argv: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// Recover the terminal in place after a loss (as the desktop app's own terminals do).
    pub keep: bool,
    /// The bridge is nobody's child: no parent, and no notes typed into one.
    pub no_parent: bool,
    pub no_notify: bool,
}
