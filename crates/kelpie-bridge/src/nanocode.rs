//! nanocode: telling that it runs in a terminal, finding the session it has open, and reading
//! that session's log for whether a turn is in flight and what was said.
//!
//! nanocode reports nothing to herdr or herdr-core, so all of this comes from its own files under
//! its home (`$NANOCODE_HOME`, else `~/.nanocode`):
//!
//! - `sessions/<id>.jsonl`: a session's log, which only grows while the session is open (an
//!   archived session is compressed to `.jsonl.zst`, and back when resumed);
//! - `sessions/<id>.owner`: the pid of the process that has the session open;
//! - `records/<hash>`: records too large to keep in the log.
//!
//! A line of the log is a JSON array: a header (`state_id`, `payload`, `records`), the state's
//! payload when `payload` is a number, then the content of each record whose value is a number,
//! in order. Any other record value is a string: `\u{2}` and the key of the record it is (in the
//! log or in `records/`); for JSON records (`b3:<hash>`), `%` and the hashes of the text chunks
//! (`c:<hash>` records) that make its text, or the text itself; for a chunk, its text. Text holding
//! JSON starts with `=`.
//!
//! The payload of the session's own state (whose `state_id` is the session id; the others are
//! sub-agents') holds `nanocode_durable_state`: the turn in flight in `operations` (`pending`
//! while it runs) with the conversation so far in its `continuation`; at rest, the conversation
//! at `latest_checkpoint`. A conversation's `messages` are a persistent vector: the nodes of
//! height `h` in `tail.levels[h - 1]`, highest first, each node's `entries` one level lower (at
//! the bottom, messages), then the messages in `tail.items`.
//!
//! The format is nanocode's own and not documented; whatever does not parse is skipped.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use kelpie_herdr::hc::{Foreground, Terminal};
use kelpie_proto::AgentStatus;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

use crate::transcript::is_session_id;

/// Kelpie's name for nanocode, which is also its program's (its `nc` alias runs the same).
pub(crate) const AGENT: &str = "nanocode";

/// Logs kept read, so that each read only parses what was added since the last one.
const CACHED_LOGS: usize = 8;
/// Longest chain of references followed.
const MAX_DEPTH: u8 = 8;
/// Tallest persistent vector read: far more messages than any conversation has.
const MAX_HEIGHT: usize = 12;
/// Hex digits of a record's hash.
const HASH_LEN: usize = 64;

/// `$NANOCODE_HOME`, else `~/.nanocode`.
pub(crate) fn default_home() -> Option<PathBuf> {
    std::env::var_os("NANOCODE_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".nanocode")))
}

/// Whether `foreground` is nanocode.
pub(crate) fn is_nanocode(foreground: &Foreground) -> bool {
    foreground.name == AGENT
        || foreground
            .argv
            .first()
            .and_then(|program| Path::new(program).file_name())
            .is_some_and(|name| name == AGENT)
}

/// The pid of nanocode in `terminal`, when nanocode is what runs there and nothing reports a
/// status (should a later nanocode report one, that is used instead).
pub(crate) fn process_in(terminal: &Terminal) -> Option<u32> {
    let foreground = terminal.foreground.as_ref()?;
    if terminal.status.is_some() || !terminal.is_live() || !is_nanocode(foreground) {
        return None;
    }
    u32::try_from(foreground.pid).ok()
}

/// A session of nanocode: its id and its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionFile {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
}

/// The session one of `pids` has open: the one whose `.owner` file holds its pid (should one
/// own several, the one written last).
pub(crate) fn session_of(home: &Path, pids: &[u32]) -> Option<SessionFile> {
    let sessions = home.join("sessions");
    fs::read_dir(&sessions)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let owner = entry.path();
            if !owner.extension().is_some_and(|e| e == "owner") {
                return None;
            }
            let id = owner.file_stem()?.to_str()?;
            let pid = fs::read_to_string(&owner)
                .ok()?
                .trim()
                .parse::<u32>()
                .ok()?;
            if !is_session_id(id) || !pids.contains(&pid) {
                return None;
            }
            let path = sessions.join(format!("{id}.jsonl"));
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some((
                modified,
                SessionFile {
                    id: id.to_owned(),
                    path,
                },
            ))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, session)| session)
}

/// What the log of a session says now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Reading {
    /// A turn is in flight.
    pub(crate) working: bool,
    /// The conversation at rest, which changes as each turn ends.
    pub(crate) checkpoint: Option<String>,
}

/// Reads where `session` stands.
pub(crate) fn read(session: &SessionFile) -> io::Result<Reading> {
    with_log(session, Log::reading)
}

/// The status a session shows: working while a turn is in flight; at rest, done when a turn
/// ended since `baseline` (its checkpoint when first read) and idle otherwise, so that sessions
/// found at rest (a resumed one, or any when the bridge starts) are not news.
pub(crate) fn status(reading: &Reading, baseline: &Reading) -> AgentStatus {
    if reading.working {
        AgentStatus::Working
    } else if reading.checkpoint != baseline.checkpoint {
        AgentStatus::Done
    } else {
        AgentStatus::Idle
    }
}

/// A session's conversation, as its log has it now.
pub(crate) struct Conversation<'a> {
    log: &'a Log,
    keys: Vec<String>,
}

impl Conversation<'_> {
    /// The keys of its messages, in order. A key names its message's content.
    pub(crate) fn keys(&self) -> &[String] {
        &self.keys
    }

    /// The message with key `key` (a message as the model's API has it).
    pub(crate) fn message(&self, key: &str) -> Option<Value> {
        self.log.json(key)
    }
}

/// Reads the conversation of `session` with `read`.
pub(crate) fn conversation<T>(
    session: &SessionFile,
    read: impl FnOnce(&Conversation<'_>) -> T,
) -> io::Result<T> {
    with_log(session, |log| {
        read(&Conversation {
            keys: log.messages(),
            log,
        })
    })
}

/// Logs read lately, the one used last at the end.
type Cache = Vec<(SessionFile, Arc<Mutex<Log>>)>;
static LOGS: Mutex<Cache> = Mutex::new(Vec::new());

/// Brings the log of `session` up to date and hands it to `read`.
fn with_log<T>(session: &SessionFile, read: impl FnOnce(&Log) -> T) -> io::Result<T> {
    let log = {
        let mut logs = LOGS.lock().expect("poisoned");
        let entry = match logs.iter().position(|(s, _)| s == session) {
            Some(index) => logs.remove(index),
            None => (
                session.clone(),
                Arc::new(Mutex::new(Log::new(session.clone()))),
            ),
        };
        let log = Arc::clone(&entry.1);
        logs.push(entry);
        if logs.len() > CACHED_LOGS {
            logs.remove(0);
        }
        log
    };
    let mut log = log.lock().expect("poisoned");
    log.update()?;
    Ok(read(&log))
}

/// What has been read of a session's log.
#[derive(Debug)]
struct Log {
    session: SessionFile,
    /// Device and inode of the file read: another file at the path is read anew.
    file: (u64, u64),
    /// Bytes read: the log up to the end of its last complete line.
    read: u64,
    records: HashMap<String, Stored>,
    /// The latest payload of the session's own state.
    state: Option<Box<RawValue>>,
}

/// A record as the log has it.
#[derive(Debug)]
enum Stored {
    /// Its content.
    Content(Box<RawValue>),
    /// Where its content is, or its text.
    Text(String),
}

#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    state_id: String,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    records: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    key: String,
    value: Value,
}

#[derive(Deserialize)]
struct State {
    nanocode_durable_state: Durable,
}

#[derive(Deserialize)]
struct Durable {
    #[serde(default)]
    operations: HashMap<String, Operation>,
    #[serde(default)]
    latest_checkpoint: Option<String>,
}

#[derive(Deserialize)]
struct Operation {
    #[serde(default)]
    status: Value,
    /// `=` and the turn's state, its conversation so far among it.
    #[serde(default)]
    continuation: Option<String>,
    #[serde(default)]
    accepted_order: Option<u64>,
}

impl Operation {
    fn running(&self) -> bool {
        self.status.as_str() == Some("pending")
    }

    fn conversation(&self) -> Option<Value> {
        parse(self.continuation.as_deref()?)
    }
}

impl Log {
    fn new(session: SessionFile) -> Self {
        Self {
            session,
            file: (0, 0),
            read: 0,
            records: HashMap::new(),
            state: None,
        }
    }

    /// Reads what was added to the log since the last time; all of it when the file was replaced.
    fn update(&mut self) -> io::Result<()> {
        let mut file = File::open(&self.session.path)?;
        let meta = file.metadata()?;
        let identity = (meta.dev(), meta.ino());
        if identity != self.file || meta.len() < self.read || !ends_line(&mut file, self.read)? {
            *self = Self::new(self.session.clone());
            self.file = identity;
        }
        if meta.len() == self.read {
            return Ok(());
        }
        file.seek(SeekFrom::Start(self.read))?;
        let mut reader = BufReader::new(file.take(meta.len() - self.read));
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // A line without its newline is still being written.
            if read == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.add(&line);
            self.read += read as u64;
        }
    }

    /// Takes in one line of the log.
    fn add(&mut self, line: &[u8]) {
        let Ok(parts) = serde_json::from_slice::<Vec<&RawValue>>(line) else {
            return;
        };
        let Some((header, body)) = parts.split_first() else {
            return;
        };
        let Ok(header) = serde_json::from_str::<Header>(header.get()) else {
            return;
        };
        let mut body = body.iter();
        if header.payload.as_ref().is_some_and(Value::is_number)
            && let Some(payload) = body.next()
            && header.state_id == self.session.id
        {
            self.state = Some((**payload).to_owned());
        }
        for record in header.records {
            let stored = match record.value {
                Value::Number(_) => match body.next() {
                    Some(content) => Stored::Content((**content).to_owned()),
                    None => return,
                },
                Value::String(text) => Stored::Text(text),
                _ => continue,
            };
            self.records.insert(record.key, stored);
        }
    }

    fn durable(&self) -> Option<Durable> {
        let state = serde_json::from_str::<State>(self.state.as_ref()?.get()).ok()?;
        Some(state.nanocode_durable_state)
    }

    fn reading(&self) -> Reading {
        self.durable()
            .map_or_else(Reading::default, |durable| Reading {
                working: durable.operations.values().any(Operation::running),
                checkpoint: durable.latest_checkpoint,
            })
    }

    /// The keys of the conversation's messages: the turn in flight's, else those at rest.
    fn messages(&self) -> Vec<String> {
        let Some(durable) = self.durable() else {
            return Vec::new();
        };
        let operations = || durable.operations.values();
        let conversation = operations()
            .filter(|op| op.running())
            .max_by_key(|op| op.accepted_order)
            .and_then(Operation::conversation)
            .or_else(|| self.json(durable.latest_checkpoint.as_deref()?))
            .or_else(|| operations().find_map(Operation::conversation));
        conversation
            .and_then(|c| Some(self.vector(c.get("messages")?)))
            .unwrap_or_default()
    }

    /// The keys a persistent vector holds, in order.
    fn vector(&self, vector: &Value) -> Vec<String> {
        let tail = &vector["tail"];
        let keys = |list: &Value| {
            list.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let levels = tail["levels"].as_array().map_or(&[][..], Vec::as_slice);
        let mut found = Vec::new();
        for (index, level) in levels.iter().enumerate().take(MAX_HEIGHT).rev() {
            for node in keys(level) {
                self.flatten(&node, index + 1, &mut found);
            }
        }
        found.extend(keys(&tail["items"]));
        found
    }

    /// Appends the keys under the node `key` of height `height`.
    fn flatten(&self, key: &str, height: usize, found: &mut Vec<String>) {
        if height == 0 {
            found.push(key.to_owned());
            return;
        }
        let Some(node) = self.json(key) else {
            return;
        };
        for entry in node["entries"].as_array().into_iter().flatten() {
            if let Some(entry) = entry.as_str() {
                self.flatten(entry, height - 1, found);
            }
        }
    }

    /// The JSON of record `key`.
    fn json(&self, key: &str) -> Option<Value> {
        self.json_at(key, 0)
    }

    fn json_at(&self, key: &str, depth: u8) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.records.get(key) {
            Some(Stored::Content(raw)) => serde_json::from_str(raw.get()).ok(),
            Some(Stored::Text(text)) => {
                if let Some(target) = text.strip_prefix('\u{2}') {
                    return self.json_at(target, depth + 1);
                }
                match text.strip_prefix('%') {
                    Some(hashes) => parse(&self.chunks(hashes, depth)?),
                    None => parse(text),
                }
            }
            None => parse(&self.external(key)?),
        }
    }

    /// The text of the chunks `hashes` name, joined.
    fn chunks(&self, hashes: &str, depth: u8) -> Option<String> {
        if hashes.is_empty() || !hashes.len().is_multiple_of(HASH_LEN) {
            return None;
        }
        let mut text = String::new();
        for start in (0..hashes.len()).step_by(HASH_LEN) {
            let hash = hashes.get(start..start + HASH_LEN)?;
            text.push_str(&self.chunk_at(&format!("c:{hash}"), depth + 1)?);
        }
        Some(text)
    }

    /// The text of the chunk record `key`.
    fn chunk_at(&self, key: &str, depth: u8) -> Option<String> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.records.get(key) {
            Some(Stored::Content(raw)) => serde_json::from_str(raw.get()).ok(),
            Some(Stored::Text(text)) => match text.strip_prefix('\u{2}') {
                Some(target) => self.chunk_at(target, depth + 1),
                None => Some(text.clone()),
            },
            None => self.external(key),
        }
    }

    /// The text of record `key` kept outside the log, in `records/` beside `sessions/`.
    fn external(&self, key: &str) -> Option<String> {
        let (_, hash) = key.split_once(':')?;
        if hash.len() != HASH_LEN || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let home = self.session.path.parent()?.parent()?;
        fs::read_to_string(home.join("records").join(hash)).ok()
    }
}

/// JSON kept as text: `=` and the JSON.
fn parse(text: &str) -> Option<Value> {
    serde_json::from_str(text.strip_prefix('=').unwrap_or(text)).ok()
}

/// Whether `file` has a line end just before `offset` (or `offset` is its start): the log read
/// so far is still the start of the file.
fn ends_line(file: &mut File, offset: u64) -> io::Result<bool> {
    if offset == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(offset - 1))?;
    let mut byte = [0];
    file.read_exact(&mut byte)?;
    Ok(byte[0] == b'\n')
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, io::Write};

    use serde_json::json;

    use super::*;

    const ID: &str = "01a27c03-7c66-7000-a1c0-98e0bec91192";

    fn hash(n: u8) -> String {
        format!("{n:02x}").repeat(32)
    }

    /// A nanocode home with one session of `ID`.
    struct Home {
        dir: tempfile::TempDir,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("sessions")).unwrap();
            fs::create_dir_all(dir.path().join("records")).unwrap();
            Self { dir }
        }

        fn session(&self) -> SessionFile {
            SessionFile {
                id: ID.into(),
                path: self.dir.path().join(format!("sessions/{ID}.jsonl")),
            }
        }

        /// Appends a line: a header with `records` (inline ones given as their content) and,
        /// when given, the payload of state `state`.
        fn line(&self, state: &str, payload: Option<Value>, records: &[(String, Value)]) {
            let mut header = json!({"type": "replace", "state_id": state, "revision": 1,
                                    "records": []});
            let mut parts = vec![];
            if let Some(payload) = &payload {
                header["payload"] = json!(payload.to_string().len());
                parts.push(payload.clone());
            }
            for (key, value) in records {
                let stored = match value {
                    Value::String(text) => json!(text),
                    content => {
                        parts.push(content.clone());
                        json!(content.to_string().len())
                    }
                };
                header["records"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"key": key, "value": stored}));
            }
            let mut line = vec![header];
            line.extend(parts);
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.session().path)
                .unwrap();
            writeln!(file, "{}", Value::Array(line)).unwrap();
        }

        fn external(&self, hash: &str, text: &str) {
            fs::write(self.dir.path().join("records").join(hash), text).unwrap();
        }
    }

    fn message(role: &str, text: &str) -> Value {
        json!({"role": role, "content": [{"type": "text", "text": text}]})
    }

    fn texts(session: &SessionFile) -> Vec<String> {
        conversation(session, |c| {
            c.keys()
                .iter()
                .map(|key| {
                    c.message(key).map_or("?".into(), |m| {
                        m["content"][0]["text"].as_str().unwrap().to_owned()
                    })
                })
                .collect()
        })
        .unwrap()
    }

    fn state(operations: Value, checkpoint: Option<&str>) -> Value {
        json!({"nanocode_session": {"session_id": ID},
               "nanocode_durable_state": {"format": 1, "operations": operations,
                                          "latest_checkpoint": checkpoint}})
    }

    #[test]
    fn finds_the_session_its_process_owns() {
        let home = Home::new();
        home.line(ID, None, &[]);
        let sessions = home.dir.path().join("sessions");
        fs::write(sessions.join(format!("{ID}.owner")), "4242\n").unwrap();
        fs::write(sessions.join("not-a-session.owner"), "4242").unwrap();
        assert_eq!(session_of(home.dir.path(), &[4242]), Some(home.session()));
        assert_eq!(session_of(home.dir.path(), &[7]), None);
        assert_eq!(session_of(&home.dir.path().join("missing"), &[4242]), None);
    }

    #[test]
    fn recognises_nanocode_by_its_program() {
        let foreground = |name: &str, argv: &[&str]| Foreground {
            name: name.into(),
            pid: 1,
            argv: argv.iter().map(|&a| a.into()).collect(),
            cwd: String::new(),
        };
        assert!(is_nanocode(&foreground("nanocode", &["nc"])));
        assert!(is_nanocode(&foreground(
            "x",
            &["/Users/x/.nanocode/bin/nanocode"]
        )));
        assert!(!is_nanocode(&foreground("nc", &["nc", "-l", "80"])));
        assert!(!is_nanocode(&foreground("zsh", &["-zsh"])));
    }

    #[test]
    fn reads_the_conversation_at_rest_through_every_form_of_record() {
        let home = Home::new();
        let session = home.session();
        // Messages: inline, a reference to an inline one, chunked text, and kept in records/.
        let (m0, m1, m2, m3, m4) = (
            format!("b3:{}", hash(1)),
            format!("b3:{}", hash(2)),
            format!("b3:{}", hash(3)),
            format!("b3:{}", hash(4)),
            format!("b3:{}", hash(5)),
        );
        let alias = format!("b3:{}", hash(6));
        let (c1, c2) = (hash(7), hash(8));
        let text = format!("={}", message("assistant", "chunked"));
        let (first, second) = text.split_at(10);
        home.external(&c2, second);
        home.external(&hash(4), &format!("={}", message("user", "external")));
        // A node of height 1 holding the first two messages, kept in records/.
        let node = format!("b3:{}", hash(9));
        home.external(&hash(9), &format!("={}", json!({"entries": [m0, alias]})));
        let checkpoint = format!("b3:{}", hash(10));
        home.line(
            "01a27c03-0000-7000-8000-000000000000",
            Some(state(json!({}), Some("b3:other"))),
            &[],
        );
        home.line(
            ID,
            Some(state(json!({}), Some(&checkpoint))),
            &[
                (m0.clone(), message("user", "first")),
                (m1.clone(), message("assistant", "second")),
                (alias, json!(format!("\u{2}{m1}"))),
                (format!("c:{c1}"), json!(first)),
                (m2.clone(), json!(format!("%{c1}{c2}"))),
                (
                    m4.clone(),
                    json!(format!("={}", message("user", "as text"))),
                ),
                (
                    checkpoint.clone(),
                    json!({"messages": {"tail": {"levels": [[node]],
                                                 "items": [m2, m3, m4]}}}),
                ),
            ],
        );
        assert_eq!(
            texts(&session),
            ["first", "second", "chunked", "external", "as text"]
        );
        assert_eq!(
            read(&session).unwrap(),
            Reading {
                working: false,
                checkpoint: Some(checkpoint),
            }
        );
    }

    #[test]
    fn a_turn_in_flight_and_its_end() {
        let home = Home::new();
        let session = home.session();
        // Not saved yet.
        home.line(ID, None, &[]);
        let start = read(&session).unwrap();
        assert_eq!(start, Reading::default());
        assert_eq!(status(&start, &start), AgentStatus::Idle);

        let (m0, m1) = (format!("b3:{}", hash(1)), format!("b3:{}", hash(2)));
        let continuation = |items: &[&str]| {
            format!(
                "={}",
                json!({"messages": {"tail": {"levels": [], "items": items}}})
            )
        };
        home.line(
            ID,
            Some(state(
                json!({"op": {"status": "pending", "accepted_order": 0,
                              "continuation": continuation(&[&m0])}}),
                None,
            )),
            &[(m0.clone(), message("user", "hi"))],
        );
        let working = read(&session).unwrap();
        assert_eq!(status(&working, &start), AgentStatus::Working);
        assert_eq!(texts(&session), ["hi"]);

        // A line still being written is left for the next read.
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session.path)
            .unwrap();
        write!(file, "[{{\"state_id\":").unwrap();
        drop(file);
        assert_eq!(texts(&session), ["hi"]);
        let partial = fs::read(&session.path).unwrap();
        let cut = partial.iter().rposition(|&b| b == b'\n').unwrap() + 1;
        fs::write(&session.path, &partial[..cut]).unwrap();

        home.line(
            ID,
            Some(state(json!({}), Some("b3:cp"))),
            &[
                (m1.clone(), message("assistant", "hello")),
                (
                    "b3:cp".into(),
                    json!({"messages": {"tail": {"levels": [], "items": [m0, m1]}}}),
                ),
            ],
        );
        let done = read(&session).unwrap();
        assert_eq!(status(&done, &start), AgentStatus::Done);
        // Found at rest: nothing ended since.
        assert_eq!(status(&done, &done), AgentStatus::Idle);
        assert_eq!(texts(&session), ["hi", "hello"]);
    }

    #[test]
    fn a_replaced_log_is_read_anew() {
        let home = Home::new();
        let session = home.session();
        let m0 = format!("b3:{}", hash(1));
        let rest = |text: &str| {
            [
                (m0.clone(), message("user", text)),
                (
                    "b3:cp".to_owned(),
                    json!({"messages": {"tail": {"levels": [], "items": [m0]}}}),
                ),
            ]
        };
        home.line(ID, Some(state(json!({}), Some("b3:cp"))), &rest("before"));
        assert_eq!(texts(&session), ["before"]);
        // As when the session is archived and resumed: another file at the same path.
        fs::remove_file(&session.path).unwrap();
        home.line(ID, Some(state(json!({}), Some("b3:cp"))), &rest("after"));
        assert_eq!(texts(&session), ["after"]);
    }

    #[test]
    fn what_does_not_parse_is_skipped() {
        let home = Home::new();
        let session = home.session();
        let mut file = fs::File::create(&session.path).unwrap();
        writeln!(file, "not json").unwrap();
        writeln!(file, "{{\"type\": \"acquire\", \"state_id\": \"{ID}\"}}").unwrap();
        writeln!(file, "[]").unwrap();
        writeln!(file, "[{{\"state_id\": \"{ID}\", \"payload\": 3}}]").unwrap();
        drop(file);
        home.line(
            ID,
            Some(json!({"nanocode_durable_state": {"operations": {},
                        "latest_checkpoint": "b3:cp"}})),
            &[
                (
                    "b3:cp".into(),
                    json!({"messages": {"tail": {"levels": [["b3:missing"]],
                                                 "items": ["b3:gone", 7]}}}),
                ),
                (format!("b3:{}", hash(1)), json!(format!("%{}", "zz"))),
            ],
        );
        assert_eq!(texts(&session), ["?"]);
        let mut by_key = BTreeMap::new();
        conversation(&session, |c| {
            for key in c.keys() {
                by_key.insert(key.clone(), c.message(key));
            }
        })
        .unwrap();
        assert_eq!(by_key.get("b3:gone"), Some(&None));
        assert_eq!(read(&session).unwrap().checkpoint.as_deref(), Some("b3:cp"));
    }
}
