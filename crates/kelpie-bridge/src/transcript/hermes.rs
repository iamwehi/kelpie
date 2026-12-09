//! Hermes' conversations: the SQLite database `state.db` of a Hermes home (`~/.hermes`, and one per
//! profile in `~/.hermes/profiles/<name>`).
//!
//! Its `messages` table holds one row per message in `id` order, in the shape of the chat
//! completions API: `role` (`user`, `assistant`, `tool`, `system`), `content` (text),
//! `tool_calls` on assistant rows (JSON: `[{"id", "function": {"name", "arguments"}}]`, the
//! arguments a JSON string) and `tool_call_id` on tool rows. Rows are only added while a
//! conversation goes on, so a read returns the rows after the last one seen.
//!
//! The conversation of a pane is the one herdr's Hermes integration reports, else the one most
//! recently active since the agent started among those Hermes recorded for the pane's directory
//! (`sessions.cwd`; a terminal session whose directory is not recorded yet comes after those), in
//! the database the agent holds open or, without one, any profile's.

use std::path::{Path, PathBuf};

use kelpie_proto::{
    MAX_TRANSCRIPT_ITEMS, MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptItem,
};
use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{
    AgentPane, Located, Page, TranscriptError, clip, is_session_id, open_database,
    process::Process, reported_id, tool_call,
};

const DATABASE: &str = "state.db";

/// `$HERMES_HOME`, else `~/.hermes`.
pub(super) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("HERMES_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".hermes")))
}

/// The databases of the Hermes home `dir` and of its profiles.
fn databases(dir: &Path) -> Vec<PathBuf> {
    let mut profiles: Vec<PathBuf> = std::fs::read_dir(dir.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path().join(DATABASE))
        .collect();
    profiles.sort();
    std::iter::once(dir.join(DATABASE))
        .chain(profiles)
        .filter(|path| path.is_file())
        .collect()
}

/// The databases of `dir` the agent holds open (directly or through its `-wal`/`-shm` files).
fn held(dir: &Path, process: &Process) -> Vec<PathBuf> {
    let Ok(root) = std::fs::canonicalize(dir) else {
        return Vec::new();
    };
    databases(dir)
        .into_iter()
        .filter(|db| {
            let Ok(db) = std::fs::canonicalize(db) else {
                return false;
            };
            let files = ["", "-wal", "-shm"].map(|suffix| {
                let mut name = db.clone().into_os_string();
                name.push(suffix);
                PathBuf::from(name)
            });
            process
                .open_inside(&root)
                .any(|open| files.iter().any(|file| file == open))
        })
        .collect()
}

/// One row from the database at `path`; `None` when there is none or the database cannot be read
/// (another profile's may still have it).
fn query<T>(
    path: &Path,
    row: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
) -> Option<T> {
    let db = open_database(path).ok()?;
    row(&db).optional().ok().flatten()
}

/// The conversation of the Hermes in `pane`.
pub(super) fn locate(
    dir: &Path,
    pane: &AgentPane,
    process: &Process,
) -> Result<Located, TranscriptError> {
    if let Some(id) = reported_id(pane) {
        for path in databases(dir) {
            let found = query(&path, |db| {
                db.query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
            });
            if found.is_some() {
                return Ok(Located {
                    session: id.to_owned(),
                    path,
                });
            }
        }
        return Err(TranscriptError::NotFound);
    }
    let mut directories = pane.directories();
    let (Some(first), second) = (directories.next(), directories.next()) else {
        return Err(TranscriptError::NotFound);
    };
    let second = second.unwrap_or(first);
    let since = process.started_ms() as f64 / 1000.0;
    let candidates = match held(dir, process) {
        held if held.is_empty() => databases(dir),
        held => held,
    };
    // A directory match first, then the most recent activity.
    let mut best: Option<((bool, f64), Located)> = None;
    for path in candidates {
        let found = query(&path, |db| {
            db.query_row(
                "SELECT id, cwd IS NOT NULL, coalesce(last_activity_at, started_at) AS active
                 FROM sessions
                 WHERE (cwd IN (?1, ?2) OR (cwd IS NULL AND source IN ('cli', 'tui')))
                   AND active >= ?3
                 ORDER BY cwd IS NOT NULL DESC, active DESC LIMIT 1",
                rusqlite::params![first, second, since],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (row.get(1)?, row.get::<_, f64>(2)?),
                    ))
                },
            )
        });
        if let Some((session, rank)) = found.filter(|(id, _)| is_session_id(id))
            && best.as_ref().is_none_or(|(top, _)| rank > *top)
        {
            best = Some((rank, Located { session, path }));
        }
    }
    best.map(|(_, located)| located)
        .ok_or(TranscriptError::NotFound)
}

/// Reads the messages after `position` (a row id), or the recent conversation.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    _branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    let db = open_database(&located.path)?;
    let after = position.and_then(|p| p.parse::<i64>().ok());
    const COLUMNS: &str = "id, role, content, tool_calls, tool_call_id";
    let sql = match after {
        Some(_) => {
            format!("SELECT {COLUMNS} FROM messages WHERE session_id = ?1 AND id > ?2 ORDER BY id")
        }
        None => format!(
            "SELECT * FROM (
                 SELECT {COLUMNS} FROM messages WHERE session_id = ?1 AND id > ?2
                 ORDER BY id DESC LIMIT {MAX_TRANSCRIPT_ITEMS}
             ) ORDER BY id"
        ),
    };
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params![located.session, after.unwrap_or(0)])?;
    let mut items = Vec::new();
    let mut last = after.unwrap_or(0);
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let role: String = row.get(1)?;
        let content: Option<String> = row.get(2)?;
        let tool_calls: Option<String> = row.get(3)?;
        let tool_call_id: Option<String> = row.get(4)?;
        last = last.max(id);
        count += 1;
        let content = content.unwrap_or_default();
        match role.as_str() {
            "user" if !content.trim().is_empty() => items.push(TranscriptItem::User {
                id: id.to_string(),
                text: clip(content.trim(), MAX_TRANSCRIPT_TEXT),
            }),
            "assistant" => {
                if !content.trim().is_empty() {
                    items.push(TranscriptItem::Assistant {
                        id: id.to_string(),
                        text: clip(&content, MAX_TRANSCRIPT_TEXT),
                    });
                }
                call_items(id, tool_calls.as_deref(), &mut items);
            }
            "tool" => items.push(TranscriptItem::ToolResult {
                id: id.to_string(),
                tool_id: tool_call_id.unwrap_or_default(),
                text: clip(content.trim(), MAX_TRANSCRIPT_TOOL_TEXT),
                is_error: false,
            }),
            // The system prompt, and whatever comes later.
            _ => {}
        }
    }
    Ok(Page {
        items,
        position: last.to_string(),
        reset: after.is_none(),
        truncated: after.is_none() && count >= MAX_TRANSCRIPT_ITEMS,
        branches: Vec::new(),
        live: true,
    })
}

/// Appends the tool calls of the assistant message in row `id`.
fn call_items(id: i64, tool_calls: Option<&str>, out: &mut Vec<TranscriptItem>) {
    let calls = tool_calls
        .and_then(|json| serde_json::from_str::<Vec<Value>>(json).ok())
        .unwrap_or_default();
    for (index, call) in calls.iter().enumerate() {
        let function = call.get("function").unwrap_or(call);
        let text =
            |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        // Arguments are JSON in a string; shown as they are when they do not parse.
        let arguments = match function.get("arguments") {
            Some(Value::String(json)) => {
                serde_json::from_str(json).unwrap_or_else(|_| Value::String(json.clone()))
            }
            Some(other) => other.clone(),
            None => Value::Null,
        };
        out.push(tool_call(
            format!("{id}:call:{index}"),
            &text(call, "id").unwrap_or_default(),
            &text(function, "name").unwrap_or_else(|| "tool".to_owned()),
            Some(&arguments),
        ));
    }
}

#[cfg(test)]
mod tests {
    use kelpie_herdr::generated::success_response::PaneInfo;
    use rusqlite::{Connection, params};
    use serde_json::json;

    use super::*;

    /// The columns of Hermes' `sessions` and `messages` tables this adapter reads.
    fn database(dir: &Path) -> Connection {
        let db = Connection::open(dir.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL,
                 cwd TEXT, last_activity_at REAL);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                 role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT,
                 tool_name TEXT, timestamp REAL NOT NULL);
             INSERT INTO sessions (id, source, started_at) VALUES ('s_1', 'cli', 1.0), ('s_2', 'cli', 2.0);",
        )
        .unwrap();
        db
    }

    fn message(
        db: &Connection,
        session: &str,
        role: &str,
        content: Option<&str>,
        calls: Option<Value>,
        call_id: Option<&str>,
    ) {
        db.execute(
            "INSERT INTO messages (session_id, role, content, tool_calls, tool_call_id, timestamp)
             VALUES (?1, ?2, ?3, ?4, ?5, 1.0)",
            params![
                session,
                role,
                content,
                calls.map(|c| c.to_string()),
                call_id
            ],
        )
        .unwrap();
    }

    #[test]
    fn messages_become_items_and_later_ones_follow_the_position() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(dir.path());
        let located = Located {
            session: "s_1".into(),
            path: dir.path().join("state.db"),
        };
        message(&db, "s_1", "system", Some("You are Hermes."), None, None);
        message(&db, "s_1", "user", Some("list files"), None, None);
        message(&db, "s_2", "user", Some("elsewhere"), None, None);
        message(
            &db,
            "s_1",
            "assistant",
            Some(""),
            Some(json!([{"id": "call_1", "type": "function",
                "function": {"name": "terminal", "arguments": "{\"command\": \"ls\"}"}}])),
            None,
        );
        message(&db, "s_1", "tool", Some("a\nb\n"), None, Some("call_1"));

        let first = read(&located, None, None).unwrap();
        assert!(first.reset && !first.truncated);
        assert_eq!(first.position, "5");
        assert_eq!(
            first.items,
            [
                TranscriptItem::User {
                    id: "2".into(),
                    text: "list files".into()
                },
                TranscriptItem::ToolCall {
                    id: "4:call:0".into(),
                    tool_id: "call_1".into(),
                    name: "terminal".into(),
                    summary: "ls".into(),
                    input: Some("{\n  \"command\": \"ls\"\n}".into()),
                },
                TranscriptItem::ToolResult {
                    id: "5".into(),
                    tool_id: "call_1".into(),
                    text: "a\nb".into(),
                    is_error: false
                },
            ]
        );

        assert!(read(&located, Some("5"), None).unwrap().items.is_empty());
        message(&db, "s_1", "assistant", Some("Two files."), None, None);
        let next = read(&located, Some("5"), None).unwrap();
        assert!(!next.reset);
        assert_eq!(
            next.items,
            [TranscriptItem::Assistant {
                id: "6".into(),
                text: "Two files.".into()
            }]
        );
    }

    #[test]
    fn sessions_are_located_by_the_reported_id() {
        let dir = tempfile::tempdir().unwrap();
        let _db = database(dir.path());
        let pane = |id: &str| -> AgentPane {
            AgentPane::herdr(serde_json::from_value::<PaneInfo>(json!({
                "pane_id": "w1:p1", "terminal_id": "t", "workspace_id": "w1", "tab_id": "w1:t1",
                "focused": false, "agent_status": "idle", "revision": 0, "agent": "hermes",
                "agent_session": {"source": "plugin", "agent": "hermes", "kind": "id", "value": id},
            }))
            .unwrap())
        };
        let none = Process::default();
        assert_eq!(
            locate(dir.path(), &pane("s_1"), &none).unwrap().session,
            "s_1"
        );
        assert!(matches!(
            locate(dir.path(), &pane("nope"), &none),
            Err(TranscriptError::NotFound)
        ));
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            locate(empty.path(), &pane("s_1"), &none),
            Err(TranscriptError::NotFound)
        ));

        // A profile's session, reported by id.
        let profile = dir.path().join("profiles/coder");
        std::fs::create_dir_all(&profile).unwrap();
        database(&profile)
            .execute(
                "INSERT INTO sessions (id, source, started_at) VALUES ('p_1', 'cli', 3.0)",
                [],
            )
            .unwrap();
        let located = locate(dir.path(), &pane("p_1"), &none).unwrap();
        assert_eq!(located.path, profile.join("state.db"));
    }

    /// A pane without a reported session, in `cwd`, whose agent started at `started` seconds.
    fn unreported(cwd: &str, started: u64) -> (AgentPane, Process) {
        let pane = AgentPane {
            pane_id: "t1".into(),
            agent: Some("hermes".into()),
            cwd: Some(cwd.into()),
            ..AgentPane::default()
        };
        let process = Process {
            started: Some(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(started),
            ),
            open: Vec::new(),
        };
        (pane, process)
    }

    fn session(db: &Connection, id: &str, cwd: &str, started: f64, active: Option<f64>) {
        db.execute(
            "INSERT INTO sessions (id, source, started_at, cwd, last_activity_at)
             VALUES (?1, 'cli', ?2, ?3, ?4)",
            params![id, started, cwd, active],
        )
        .unwrap();
    }

    #[test]
    fn without_a_report_the_directory_and_activity_since_the_start_find_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(dir.path());
        session(&db, "old", "/w", 100.0, Some(150.0));
        session(&db, "elsewhere", "/x", 1000.0, Some(1100.0));
        session(&db, "resumed", "/w", 100.0, Some(1050.0));
        session(&db, "fresh", "/w", 1010.0, None);
        db.execute(
            "INSERT INTO sessions (id, source, started_at) VALUES ('nowhere', 'tui', 1090.0),
                 ('telegram', 'telegram', 1095.0)",
            [],
        )
        .unwrap();

        let (pane, process) = unreported("/w", 1000);
        assert_eq!(
            locate(dir.path(), &pane, &process).unwrap().session,
            "resumed"
        );
        // Without a session of its directory, a terminal session of unknown directory.
        let (pane, process) = unreported("/y", 1000);
        assert_eq!(
            locate(dir.path(), &pane, &process).unwrap().session,
            "nowhere"
        );
        let (pane, process) = unreported("/w", 2000);
        assert!(matches!(
            locate(dir.path(), &pane, &process),
            Err(TranscriptError::NotFound)
        ));

        // The newest across profiles, or only the database the agent holds open.
        let profile = dir.path().join("profiles/work");
        std::fs::create_dir_all(&profile).unwrap();
        session(&database(&profile), "p", "/w", 1060.0, None);
        let (pane, mut process) = unreported("/w", 1000);
        let located = locate(dir.path(), &pane, &process).unwrap();
        assert_eq!(located.session, "p");
        assert_eq!(located.path, profile.join("state.db"));
        process.open = vec![
            std::fs::canonicalize(dir.path())
                .unwrap()
                .join("state.db-wal"),
        ];
        let located = locate(dir.path(), &pane, &process).unwrap();
        assert_eq!(located.session, "resumed");
    }
}
