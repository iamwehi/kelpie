//! Agents' conversations as structured items (`GET /v1/panes/{id}/transcript`).
//!
//! The bridge does not parse the terminal. It reads the record the agent itself keeps of its
//! conversation, through an adapter per agent kind, and turns it into
//! [`kelpie_proto::TranscriptItem`]s:
//!
//! | agent | record | adapter |
//! |---|---|---|
//! | `claude` | JSONL file, appended | [`claude`] |
//! | `codex` | JSONL file, appended | [`codex`] |
//! | `pi` | JSONL file holding a tree of entries (branches) | [`pi`] |
//! | `opencode` | SQLite, rows updated in place | [`opencode`] |
//! | `hermes` | SQLite | [`hermes`] |
//!
//! Which conversation belongs to a pane comes from herdr (`agent_session`, reported by herdr's
//! agent integrations). Without that (on herdr-core, or without the integration) it comes from
//! the agent's process ([`process`]): Claude Code's own record of it, else the file the agent
//! holds open, else the newest conversation of its directory written since it started
//! (opencode's also by the session title it puts in the terminal's). When there is no adapter or
//! no record, the request fails with 404 and the app shows the terminal instead.
//!
//! These formats are internal to the agents and change: adapters skip whatever they do not
//! understand rather than fail.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use kelpie_herdr::{
    CallError,
    generated::success_response::{AgentSessionRefKind, PaneInfo},
    hc,
};
use kelpie_proto::{MAX_TRANSCRIPT_ITEMS, Transcript, TranscriptBranch, TranscriptItem};
use serde_json::Value;

use crate::{
    backend::{Backend, BackendError},
    config::TranscriptsConfig,
    sync_core::agent_kind,
};

pub mod claude;
pub mod codex;
pub mod hermes;
pub mod nanocode;
pub mod opencode;
pub mod pi;
pub(crate) mod process;

const MAX_SUMMARY: usize = 200;
/// Input fields that say what a tool call does, most telling first.
const SUMMARY_FIELDS: &[&str] = &[
    "command",
    "file_path",
    "filePath",
    "notebook_path",
    "path",
    "pattern",
    "query",
    "url",
    "description",
    "skill",
    "prompt",
];

/// Whether the app may read transcripts, and where each agent keeps them.
#[derive(Debug, Clone, Default)]
pub struct TranscriptPolicy {
    /// Claude Code's configuration directory (`~/.claude`).
    claude_dir: Option<PathBuf>,
    /// Codex's home (`~/.codex`).
    codex_dir: Option<PathBuf>,
    /// pi's agent directory (`~/.pi/agent`).
    pi_dir: Option<PathBuf>,
    /// opencode's database (`~/.local/share/opencode/opencode.db`).
    opencode_db: Option<PathBuf>,
    /// Hermes' home (`~/.hermes`).
    hermes_dir: Option<PathBuf>,
    /// nanocode's home (`~/.nanocode`).
    nanocode_dir: Option<PathBuf>,
}

impl TranscriptPolicy {
    /// On, reading every supported agent's record from its usual place.
    pub fn standard() -> Self {
        Self {
            claude_dir: claude::default_dir(),
            codex_dir: codex::default_dir(),
            pi_dir: pi::default_dir(),
            opencode_db: opencode::default_db(),
            hermes_dir: hermes::default_dir(),
            nanocode_dir: nanocode::default_dir(),
        }
    }

    pub fn from_config(config: &TranscriptsConfig) -> Self {
        if config.enabled {
            Self::standard()
        } else {
            Self::disabled()
        }
    }

    /// No agent's record is read.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Claude Code's transcripts read from `dir` instead of `~/.claude` (tests use their own).
    pub fn with_claude_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.claude_dir = Some(dir.into());
        self
    }

    /// Codex's sessions read from `dir` instead of `~/.codex`.
    pub fn with_codex_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.codex_dir = Some(dir.into());
        self
    }

    /// pi's sessions read from `dir` instead of `~/.pi/agent`.
    pub fn with_pi_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.pi_dir = Some(dir.into());
        self
    }

    /// opencode's conversations read from the database at `path`.
    pub fn with_opencode_db(mut self, path: impl Into<PathBuf>) -> Self {
        self.opencode_db = Some(path.into());
        self
    }

    /// Hermes' conversations read from `dir` instead of `~/.hermes`.
    pub fn with_hermes_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.hermes_dir = Some(dir.into());
        self
    }

    /// nanocode's sessions read from `dir` instead of `~/.nanocode` (for its status too).
    pub fn with_nanocode_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.nanocode_dir = Some(dir.into());
        self
    }

    /// nanocode's home: where its sessions' status is read, whether or not transcripts are.
    pub(crate) fn nanocode_home(&self) -> Option<PathBuf> {
        self.nanocode_dir.clone().or_else(nanocode::default_dir)
    }

    pub fn enabled(&self) -> bool {
        self.claude_dir.is_some()
            || self.codex_dir.is_some()
            || self.pi_dir.is_some()
            || self.opencode_db.is_some()
            || self.hermes_dir.is_some()
            || self.nanocode_dir.is_some()
    }
}

/// Why a transcript could not be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TranscriptError {
    #[error("reading transcripts is turned off on this host")]
    Disabled,
    #[error("no agent runs in this pane")]
    NoAgent,
    #[error("conversations of {0} can only be shown as a terminal")]
    Unsupported(String),
    #[error("this agent's transcript was not found")]
    NotFound,
    #[error("cannot read the transcript: {0}")]
    Io(#[from] io::Error),
    #[error("cannot read the agent's database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Backend(#[from] BackendError),
}

impl From<CallError> for TranscriptError {
    fn from(e: CallError) -> Self {
        Self::Backend(e.into())
    }
}

impl From<hc::CallError> for TranscriptError {
    fn from(e: hc::CallError) -> Self {
        Self::Backend(e.into())
    }
}

/// What the adapters need to know of an agent's pane, from either backend.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentPane {
    pub(crate) pane_id: String,
    /// Kelpie's name of the agent (`claude`, `codex`, ...).
    pub(crate) agent: Option<String>,
    /// The conversation, as the agent's integration reported it to herdr.
    pub(crate) session: Option<SessionRef>,
    pub(crate) cwd: Option<String>,
    pub(crate) foreground_cwd: Option<String>,
    /// The foreground processes, when already known (herdr-core); else asked of herdr.
    pub(crate) pids: Option<Vec<u32>>,
    /// The terminal's title, as the agent set it.
    pub(crate) title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionRef {
    Id(String),
    Path(String),
}

impl AgentPane {
    pub(crate) fn herdr(pane: PaneInfo) -> Self {
        Self {
            agent: pane.agent,
            session: pane.agent_session.map(|s| match s.kind {
                AgentSessionRefKind::Id => SessionRef::Id(s.value),
                AgentSessionRefKind::Path => SessionRef::Path(s.value),
            }),
            cwd: pane.cwd,
            foreground_cwd: pane.foreground_cwd,
            pids: None,
            title: None,
            pane_id: pane.pane_id,
        }
    }

    pub(crate) fn core(terminal: hc::Terminal) -> Self {
        let foreground = terminal.foreground.as_ref();
        Self {
            agent: terminal
                .status
                .as_ref()
                .map(|s| agent_kind(s.app.as_deref().unwrap_or("agent")))
                .or_else(|| {
                    crate::nanocode::process_in(&terminal).map(|_| crate::nanocode::AGENT.into())
                }),
            session: None,
            cwd: Some(terminal.cwd.clone()).filter(|c| !c.is_empty()),
            foreground_cwd: foreground.map(|f| f.cwd.clone()).filter(|c| !c.is_empty()),
            pids: Some(
                foreground
                    .and_then(|f| u32::try_from(f.pid).ok())
                    .into_iter()
                    .collect(),
            ),
            title: Some(terminal.title).filter(|t| !t.is_empty()),
            pane_id: terminal.address,
        }
    }

    /// The directories the agent may have been started in, most likely first.
    pub(crate) fn directories(&self) -> impl Iterator<Item = &str> {
        let fallback = self
            .cwd
            .as_deref()
            .filter(|c| Some(*c) != self.foreground_cwd.as_deref());
        self.foreground_cwd.as_deref().into_iter().chain(fallback)
    }
}

/// A conversation and the file (or database) that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located {
    /// Identifies the conversation; never contains `:`.
    pub(crate) session: String,
    pub(crate) path: PathBuf,
}

/// What an adapter read.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) items: Vec<TranscriptItem>,
    /// Where the next read continues; the adapter's own notation.
    pub(crate) position: String,
    /// `items` are the whole (recent) conversation, not what follows the given position.
    pub(crate) reset: bool,
    pub(crate) truncated: bool,
    pub(crate) branches: Vec<TranscriptBranch>,
    pub(crate) live: bool,
}

impl Page {
    /// Keeps the last [`MAX_TRANSCRIPT_ITEMS`] of a whole conversation.
    fn limit(mut self) -> Self {
        if self.reset && self.items.len() > MAX_TRANSCRIPT_ITEMS {
            self.items.drain(..self.items.len() - MAX_TRANSCRIPT_ITEMS);
            self.truncated = true;
            let kept: std::collections::HashSet<&str> =
                self.items.iter().filter_map(item_id).collect();
            self.branches
                .retain(|branch| kept.contains(branch.item_id.as_str()));
        }
        self
    }
}

fn item_id(item: &TranscriptItem) -> Option<&str> {
    match item {
        TranscriptItem::User { id, .. }
        | TranscriptItem::Assistant { id, .. }
        | TranscriptItem::ToolCall { id, .. }
        | TranscriptItem::ToolResult { id, .. } => Some(id),
        TranscriptItem::Unknown => None,
    }
}

/// Reads the transcript of the agent in `pane_id`: what follows the cursor `after`, or the recent
/// conversation when there is no cursor or it belongs to another conversation. `branch` asks for
/// another branch than the one the agent is on (see [`TranscriptBranch`]).
pub(crate) async fn read(
    herdr: &Backend,
    policy: &TranscriptPolicy,
    pane_id: &str,
    after: Option<&str>,
    branch: Option<&str>,
) -> Result<Transcript, TranscriptError> {
    if !policy.enabled() {
        return Err(TranscriptError::Disabled);
    }
    let mut pane = match herdr {
        Backend::Herdr(client) => AgentPane::herdr(client.pane_get(pane_id).await?),
        Backend::Core(client) => AgentPane::core(client.get(pane_id).await?),
    };
    if let (None, None, Backend::Herdr(client)) = (&pane.session, &pane.pids, herdr) {
        // Nothing reported: the agent's processes are the way to its conversation.
        let info = client.pane_process_info(pane_id).await?;
        pane.pids = Some(info.foreground_processes.iter().map(|p| p.pid).collect());
    }
    let agent = pane.agent.clone().ok_or(TranscriptError::NoAgent)?;
    let unsupported = || TranscriptError::Unsupported(agent.clone());
    type Reader = fn(&Located, Option<&str>, Option<&str>) -> Result<Page, TranscriptError>;
    let (located, reader): (Located, Reader) = match agent.as_str() {
        "claude" => {
            let dir = policy.claude_dir.clone().ok_or_else(unsupported)?;
            (
                blocking(move || claude::locate(&dir, &pane)).await?,
                claude::read,
            )
        }
        "codex" => {
            let dir = policy.codex_dir.clone().ok_or_else(unsupported)?;
            let located = blocking(move || codex::locate(&dir, &pane, &inspect(&pane))).await?;
            (located, codex::read)
        }
        "pi" => {
            let dir = policy.pi_dir.clone().ok_or_else(unsupported)?;
            let located = blocking(move || pi::locate(&dir, &pane, &inspect(&pane))).await?;
            (located, pi::read)
        }
        "opencode" => {
            let db = policy.opencode_db.clone().ok_or_else(unsupported)?;
            let located = blocking(move || opencode::locate(&db, &pane, &inspect(&pane))).await?;
            (located, opencode::read)
        }
        "hermes" => {
            let dir = policy.hermes_dir.clone().ok_or_else(unsupported)?;
            let located = blocking(move || hermes::locate(&dir, &pane, &inspect(&pane))).await?;
            (located, hermes::read)
        }
        "nanocode" => {
            let dir = policy.nanocode_dir.clone().ok_or_else(unsupported)?;
            let located = blocking(move || nanocode::locate(&dir, &pane)).await?;
            (located, nanocode::read)
        }
        _ => return Err(unsupported()),
    };
    let position = after
        .and_then(|cursor| cursor.split_once(':'))
        .filter(|(session, _)| *session == located.session)
        .map(|(_, position)| position.to_owned());
    let branch = branch.map(str::to_owned);
    let page = {
        let located = located.clone();
        blocking(move || reader(&located, position.as_deref(), branch.as_deref())).await?
    }
    .limit();
    // Never log the path (it names the project) or any content.
    tracing::debug!(pane = %pane_id, %agent, items = page.items.len(), reset = page.reset, "transcript");
    Ok(Transcript {
        pane_id: pane_id.to_owned(),
        agent,
        cursor: format!("{}:{}", located.session, page.position),
        session: located.session,
        items: page.items,
        reset: page.reset,
        truncated: page.truncated,
        branches: page.branches,
        live: page.live,
    })
}

/// The agent's processes, when they are what finds its conversation.
fn inspect(pane: &AgentPane) -> process::Process {
    match (&pane.session, &pane.pids) {
        (None, Some(pids)) => process::Process::inspect(pids),
        _ => process::Process::default(),
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, TranscriptError> + Send + 'static,
) -> Result<T, TranscriptError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// The session id herdr reports for `pane`, if it reports one by id.
fn reported_id(pane: &AgentPane) -> Option<&str> {
    match &pane.session {
        Some(SessionRef::Id(id)) if is_session_id(id) => Some(id),
        _ => None,
    }
}

/// The transcript file herdr reports for `pane`, if it reports one by path.
fn reported_path(pane: &AgentPane) -> Option<&Path> {
    match &pane.session {
        Some(SessionRef::Path(path)) => Some(Path::new(path)),
        _ => None,
    }
}

/// A transcript named by its path, accepted only as a `.jsonl` file inside `root`: the path
/// comes from whatever reported it to herdr, and the bridge reads nothing else on its say-so.
fn file_inside(root: &Path, path: &Path) -> Option<Located> {
    let root = fs::canonicalize(root).ok()?;
    let path = fs::canonicalize(path).ok()?;
    let session = path.file_stem()?.to_str()?;
    (path.starts_with(&root)
        && path.extension().is_some_and(|e| e == "jsonl")
        && is_session_id(session)
        && path.is_file())
    .then(|| Located {
        session: session.to_owned(),
        path: path.clone(),
    })
}

/// Session ids are UUIDs or similar short tokens; anything that could leave a directory, or
/// break the cursor's `session:position` form, is refused.
pub(crate) fn is_session_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// When `path` last changed.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Of `files`, the one changed last that `process` can have written (changed since it started).
fn newest_written(
    files: impl IntoIterator<Item = PathBuf>,
    process: &process::Process,
) -> Option<PathBuf> {
    files
        .into_iter()
        .filter_map(|file| Some((modified(&file)?, file)))
        .filter(|(time, _)| process.since(*time))
        .max_by_key(|(time, _)| *time)
        .map(|(_, file)| file)
}

/// The first line of `path` as JSON: the header of agents' session files. It can hold long
/// instructions, so up to 1 MiB of it is read.
fn first_line(path: &Path) -> Option<Value> {
    use io::Read;
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?.take(1 << 20))
        .read_line(&mut line)
        .ok()?;
    serde_json::from_str(&line).ok()
}

/// Opens an agent's database without ever writing to it.
fn open_database(path: &Path) -> Result<rusqlite::Connection, TranscriptError> {
    use rusqlite::OpenFlags;
    if !path.is_file() {
        return Err(TranscriptError::NotFound);
    }
    let db = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(db)
}

/// How far back the first read of a long appended file goes. Much of such a file is bookkeeping,
/// so this is far more bytes than the items it yields.
const MAX_INITIAL_BYTES: u64 = 16 * 1024 * 1024;
/// Most bytes parsed per request; the rest comes with the next one.
const MAX_READ_BYTES: u64 = 32 * 1024 * 1024;

/// Parses the complete lines of the appended file `path` from `position` (a byte offset) or,
/// without a usable one, its last [`MAX_INITIAL_BYTES`]. `parse` gets a line and its offset, and
/// appends the items it holds.
fn tail_file(
    path: &Path,
    position: Option<&str>,
    parse: fn(&[u8], u64, &mut Vec<TranscriptItem>),
) -> io::Result<Page> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // An offset past the end means the file was replaced: start over.
    let from = position
        .and_then(|p| p.parse::<u64>().ok())
        .filter(|offset| *offset <= len);
    let reset = from.is_none();
    let mut start = from.unwrap_or_else(|| len.saturating_sub(MAX_INITIAL_BYTES));
    let truncated = reset && start > 0;
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    if truncated {
        // Most likely the middle of a line: drop the rest of it.
        start += reader.read_until(b'\n', &mut line)? as u64;
    }
    let mut items = Vec::new();
    let mut end = start;
    while end - start < MAX_READ_BYTES {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)? as u64;
        // A line without its newline is still being written.
        if line.last() != Some(&b'\n') {
            break;
        }
        parse(&line, end, &mut items);
        end += read;
    }
    Ok(Page {
        items,
        position: end.to_string(),
        reset,
        truncated,
        branches: Vec::new(),
        live: true,
    })
}

/// `text` cut to at most `max` bytes at a character boundary, with an ellipsis when cut.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// A tool call item from the call's `input` (any JSON; null for none).
fn tool_call(id: String, tool_id: &str, name: &str, input: Option<&Value>) -> TranscriptItem {
    let input = input.filter(|input| !input.is_null());
    let text = match (name, input) {
        // The app draws the questions as a form, which needs all of them.
        (QUESTION_TOOL, Some(input)) => serde_json::to_string_pretty(&shorten_previews(input))
            .ok()
            .map(|json| clip(&json, kelpie_proto::MAX_TRANSCRIPT_QUESTION_TEXT)),
        _ => input
            .and_then(|input| serde_json::to_string_pretty(input).ok())
            .map(|json| clip(&json, kelpie_proto::MAX_TRANSCRIPT_TOOL_TEXT)),
    };
    TranscriptItem::ToolCall {
        id,
        tool_id: tool_id.to_owned(),
        name: name.to_owned(),
        summary: input.map(summary).unwrap_or_default(),
        input: text,
    }
}

/// Claude Code's tool for asking the user questions.
const QUESTION_TOOL: &str = "AskUserQuestion";
/// Bytes of an option's preview kept: the app only needs to know there is one.
const MAX_PREVIEW: usize = 280;

/// `input` with each option's `preview` (a mockup or code, possibly long) cut short.
fn shorten_previews(input: &Value) -> Value {
    let mut input = input.clone();
    for question in input["questions"].as_array_mut().into_iter().flatten() {
        for option in question["options"].as_array_mut().into_iter().flatten() {
            if let Some(preview) = option.get_mut("preview")
                && let Some(text) = preview.as_str()
            {
                *preview = Value::String(clip(text, MAX_PREVIEW));
            }
        }
    }
    input
}

/// One line for a tool call: the first line of its most telling input field.
fn summary(input: &Value) -> String {
    SUMMARY_FIELDS
        .iter()
        .find_map(|field| input.get(field).and_then(Value::as_str))
        .and_then(|value| value.lines().find(|line| !line.trim().is_empty()))
        .map(|line| clip(line.trim(), MAX_SUMMARY))
        .unwrap_or_default()
}

/// Text of a message's content: a string, or blocks of which the text ones are kept.
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => block.get("text").and_then(Value::as_str).unwrap_or(""),
                Some("image") => "[image]",
                _ => "",
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn questions_are_sent_whole_with_previews_cut_short() {
        let option = |n: usize| json!({"label": format!("Option {n}"), "description": "d".repeat(300), "preview": "p".repeat(5000)});
        let questions: Vec<Value> = (0..4)
            .map(|q| {
                json!({"question": format!("Q{q}?"), "header": "H", "multiSelect": false,
                            "options": (0..4).map(option).collect::<Vec<_>>()})
            })
            .collect();
        let input = json!({"questions": questions});
        let TranscriptItem::ToolCall {
            input: Some(text), ..
        } = tool_call("c".into(), "t", QUESTION_TOOL, Some(&input))
        else {
            panic!("not a tool call");
        };
        let sent: Value = serde_json::from_str(&text).expect("whole JSON");
        assert_eq!(sent["questions"].as_array().unwrap().len(), 4);
        let preview = sent["questions"][3]["options"][3]["preview"]
            .as_str()
            .unwrap();
        assert!(preview.len() < 300 && preview.ends_with('…'));
        // Other tools keep the short cut.
        let TranscriptItem::ToolCall {
            input: Some(text), ..
        } = tool_call("c".into(), "t", "Other", Some(&input))
        else {
            panic!("not a tool call");
        };
        assert!(text.len() <= kelpie_proto::MAX_TRANSCRIPT_TOOL_TEXT + '…'.len_utf8());
    }

    #[test]
    fn clip_respects_character_boundaries() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc…");
        assert_eq!(clip("aé", 2), "a…");
    }

    #[test]
    fn a_long_conversation_keeps_its_end_and_the_forks_in_it() {
        let user = |n: usize| TranscriptItem::User {
            id: n.to_string(),
            text: String::new(),
        };
        let fork = |n: usize| TranscriptBranch {
            item_id: n.to_string(),
            index: 0,
            leaves: vec![],
        };
        let page = Page {
            items: (0..MAX_TRANSCRIPT_ITEMS + 5).map(user).collect(),
            reset: true,
            branches: vec![fork(2), fork(7)],
            ..Page::default()
        }
        .limit();
        assert!(page.truncated);
        assert_eq!(page.items.len(), MAX_TRANSCRIPT_ITEMS);
        assert_eq!(page.items[0], user(5));
        assert_eq!(page.branches, [fork(7)]);
    }

    #[test]
    fn session_ids_cannot_leave_a_directory_or_split_a_cursor() {
        for ok in [
            "0a1b-2c",
            "ses_dbff54506ffe4f9SIamqpQuGMV",
            "20261205_101500_ab12",
        ] {
            assert!(is_session_id(ok), "{ok}");
        }
        for bad in ["", "../x", "a/b", "a:b", "a.b", "a b"] {
            assert!(!is_session_id(bad), "{bad}");
        }
    }
}
