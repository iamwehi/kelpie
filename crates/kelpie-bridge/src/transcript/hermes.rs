//! Hermes' conversations: the SQLite database `<hermes home>/state.db`.
//!
//! Its `messages` table holds one row per message in `id` order, in the shape of the chat
//! completions API: `role` (`user`, `assistant`, `tool`, `system`), `content` (text),
//! `tool_calls` on assistant rows (JSON: `[{"id", "function": {"name", "arguments"}}]`, the
//! arguments a JSON string) and `tool_call_id` on tool rows. Rows are only added while a
//! conversation goes on, so a read returns the rows after the last one seen.
//!
//! Written from Hermes' documentation of this schema, not against a database Hermes made: with
//! another schema the query fails and the app shows the terminal.

use std::path::{Path, PathBuf};

use kelpie_proto::{
    MAX_TRANSCRIPT_ITEMS, MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptItem,
};
use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{
    AgentPane, Located, Page, TranscriptError, clip, open_database, reported_id, tool_call,
};

/// `$HERMES_HOME`, else `~/.hermes`.
pub(super) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("HERMES_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".hermes")))
}

/// The session herdr's Hermes integration reports for `pane`, if the database has it.
pub(super) fn locate(dir: &Path, pane: &AgentPane) -> Result<Located, TranscriptError> {
    let id = reported_id(pane).ok_or(TranscriptError::NotFound)?;
    let path = dir.join("state.db");
    open_database(&path)?
        .query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
        .optional()?
        .ok_or(TranscriptError::NotFound)?;
    Ok(Located {
        session: id.to_owned(),
        path,
    })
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
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                 role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT,
                 tool_name TEXT, timestamp REAL NOT NULL);
             INSERT INTO sessions VALUES ('s_1', 'cli', 1.0), ('s_2', 'cli', 2.0);",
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
        assert_eq!(locate(dir.path(), &pane("s_1")).unwrap().session, "s_1");
        assert!(matches!(
            locate(dir.path(), &pane("nope")),
            Err(TranscriptError::NotFound)
        ));
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            locate(empty.path(), &pane("s_1")),
            Err(TranscriptError::NotFound)
        ));
    }
}
