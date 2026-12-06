//! opencode's conversations: the SQLite database `<data dir>/opencode/opencode.db`.
//!
//! `session_message` holds a session's messages in `seq` order (`type` `user` with the text in
//! its JSON `data`; `assistant`), and `session_part` the parts of each assistant message in
//! `ordinal` order (`text`, `reasoning`, `tool`). Rows are updated in place while an answer is
//! written and when a tool finishes, so a read returns every row changed since the last one
//! (`time_updated`, milliseconds) and the client replaces the items it already has.
//!
//! This is the schema of opencode 2.x; with another one the query fails and the app shows the
//! terminal.

use std::path::{Path, PathBuf};

use kelpie_proto::{MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptItem};
use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{
    AgentPane, Located, Page, TranscriptError, clip, content_text, open_database, process::Process,
    reported_id, tool_call,
};

/// Messages of a first read; each has several parts.
const MAX_MESSAGES: u32 = 150;

/// `$XDG_DATA_HOME/opencode/opencode.db`, else `~/.local/share/opencode/opencode.db` (opencode
/// uses the XDG location on macOS too).
pub(super) fn default_db() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("share")))
        .map(|data| data.join("opencode").join("opencode.db"))
}

/// opencode puts this before the session's title in the terminal's.
const TITLE_PREFIX: &str = "OC | ";

/// The session herdr's opencode integration reports for `pane`, if the database has it. Without
/// one: the session of the agent's directory whose title opencode put in the terminal's title,
/// else the one of that directory updated last since the agent started. Sub-agents' sessions
/// (with a parent) are never the pane's.
pub(super) fn locate(
    db: &Path,
    pane: &AgentPane,
    process: &Process,
) -> Result<Located, TranscriptError> {
    let connection = open_database(db)?;
    let id = match reported_id(pane) {
        Some(id) => connection
            .query_row("SELECT id FROM session_v2 WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?,
        None => {
            let title = pane
                .title
                .as_deref()
                .map(|t| t.strip_prefix(TITLE_PREFIX).unwrap_or(t));
            let mut directories = pane.directories();
            let (Some(first), second) = (directories.next(), directories.next()) else {
                return Err(TranscriptError::NotFound);
            };
            connection
                .query_row(
                    "SELECT id FROM session_v2
                     WHERE directory IN (?1, ?2) AND parent_id IS NULL
                       AND (title = ?3 OR time_updated >= ?4)
                     ORDER BY coalesce(title = ?3, 0) DESC, time_updated DESC LIMIT 1",
                    rusqlite::params![first, second.unwrap_or(first), title, process.started_ms()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        }
    };
    Ok(Located {
        session: id.ok_or(TranscriptError::NotFound)?,
        path: db.to_owned(),
    })
}

/// Reads the rows changed since `position` (a `time_updated`), or the recent conversation.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    _branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    let db = open_database(&located.path)?;
    let since = position.and_then(|p| p.parse::<i64>().ok());
    const COLUMNS: &str = "m.id, m.type, m.data, m.time_updated, p.ordinal, p.type, p.call_id, p.data, p.time_updated";
    // `>=`: rows written in the same millisecond as the last read are sent again rather than
    // missed; the client replaces them.
    let sql = match since {
        Some(_) => format!(
            "SELECT {COLUMNS} FROM session_message m
             LEFT JOIN session_part p ON p.message_id = m.id
             WHERE m.session_id = ?1 AND m.type IN ('user', 'assistant')
               AND (m.time_updated >= ?2 OR p.time_updated >= ?2)
             ORDER BY m.seq, p.ordinal"
        ),
        None => format!(
            "SELECT {COLUMNS} FROM (
                 SELECT * FROM session_message
                 WHERE session_id = ?1 AND type IN ('user', 'assistant') AND ?2 >= 0
                 ORDER BY seq DESC LIMIT {MAX_MESSAGES}
             ) m
             LEFT JOIN session_part p ON p.message_id = m.id
             ORDER BY m.seq, p.ordinal"
        ),
    };
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params![located.session, since.unwrap_or(0)])?;
    let mut items = Vec::new();
    let mut newest = since.unwrap_or(0);
    let mut messages = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let message_id: String = row.get(0)?;
        let message_type: String = row.get(1)?;
        newest = newest
            .max(row.get::<_, i64>(3)?)
            .max(row.get::<_, Option<i64>>(8)?.unwrap_or(0));
        let first_row = messages.insert(message_id.clone());
        if message_type == "user" {
            if first_row {
                let data: String = row.get(2)?;
                user_item(&message_id, &data, &mut items);
            }
            continue;
        }
        let (Some(ordinal), Some(part_type), Some(data)) = (
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(7)?,
        ) else {
            continue;
        };
        let call_id: Option<String> = row.get(6)?;
        part_items(
            format!("{message_id}:{ordinal}"),
            &part_type,
            call_id.as_deref(),
            &data,
            &mut items,
        );
    }
    Ok(Page {
        items,
        position: newest.to_string(),
        reset: since.is_none(),
        truncated: since.is_none() && messages.len() >= MAX_MESSAGES as usize,
        branches: Vec::new(),
        live: true,
    })
}

fn user_item(id: &str, data: &str, out: &mut Vec<TranscriptItem>) {
    let Ok(data) = serde_json::from_str::<Value>(data) else {
        return;
    };
    if let Some(text) = data.get("text").and_then(Value::as_str).map(str::trim)
        && !text.is_empty()
    {
        out.push(TranscriptItem::User {
            id: id.to_owned(),
            text: clip(text, MAX_TRANSCRIPT_TEXT),
        });
    }
}

/// Appends what one part of an assistant message shows.
fn part_items(
    id: String,
    kind: &str,
    call_id: Option<&str>,
    data: &str,
    out: &mut Vec<TranscriptItem>,
) {
    let Ok(data) = serde_json::from_str::<Value>(data) else {
        return;
    };
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    match kind {
        "text" => {
            if let Some(answer) = text(&data, "text").filter(|t| !t.trim().is_empty()) {
                out.push(TranscriptItem::Assistant {
                    id,
                    text: clip(&answer, MAX_TRANSCRIPT_TEXT),
                });
            }
        }
        "tool" => {
            let state = data.get("state").cloned().unwrap_or(Value::Null);
            let tool_id = call_id
                .map(str::to_owned)
                .or_else(|| text(&data, "id"))
                .unwrap_or_else(|| id.clone());
            let name = text(&data, "name").unwrap_or_else(|| "tool".to_owned());
            let result_id = format!("{id}:result");
            out.push(tool_call(id, &tool_id, &name, state.get("input")));
            let result = match state.get("status").and_then(Value::as_str) {
                Some("completed") => Some((content_text(state.get("content")), false)),
                Some("error") => Some((
                    state
                        .get("error")
                        .and_then(|error| text(error, "message"))
                        .unwrap_or_default(),
                    true,
                )),
                // Still running.
                _ => None,
            };
            if let Some((output, is_error)) = result {
                out.push(TranscriptItem::ToolResult {
                    id: result_id,
                    tool_id,
                    text: clip(output.trim(), MAX_TRANSCRIPT_TOOL_TEXT),
                    is_error,
                });
            }
        }
        // Reasoning, and whatever comes later.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use kelpie_herdr::generated::success_response::PaneInfo;
    use rusqlite::{Connection, params};
    use serde_json::json;

    use super::*;

    /// As herdr reports sessions: no process to look at.
    fn locate(db: &Path, pane: &AgentPane) -> Result<Located, TranscriptError> {
        super::locate(db, pane, &Process::default())
    }

    /// The tables of opencode 2.4 this adapter reads, with the columns it uses.
    fn database(dir: &Path) -> (Connection, Located) {
        let path = dir.join("opencode.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE session_v2 (id text PRIMARY KEY, parent_id text,
                 directory text NOT NULL DEFAULT '', title text,
                 time_updated integer NOT NULL DEFAULT 0);
             CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL,
                 type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL,
                 time_updated integer NOT NULL, data text NOT NULL);
             CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL,
                 ordinal integer NOT NULL, type text NOT NULL, call_id text,
                 time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL,
                 PRIMARY KEY (message_id, ordinal));
             INSERT INTO session_v2 (id) VALUES ('ses_1'), ('ses_2');",
        )
        .unwrap();
        let located = Located {
            session: "ses_1".into(),
            path,
        };
        (db, located)
    }

    fn message(db: &Connection, id: &str, kind: &str, seq: i64, at: i64, data: Value) {
        db.execute(
            "INSERT INTO session_message VALUES (?1, 'ses_1', ?2, ?3, ?4, ?4, ?5)",
            params![id, kind, seq, at, data.to_string()],
        )
        .unwrap();
    }

    fn part(db: &Connection, message: &str, ordinal: i64, kind: &str, at: i64, data: Value) {
        db.execute(
            "INSERT OR REPLACE INTO session_part VALUES (?1, 'ses_1', ?2, ?3, ?4, ?5, ?5, ?6)",
            params![
                message,
                ordinal,
                kind,
                (kind == "tool").then_some("call_1"),
                at,
                data.to_string()
            ],
        )
        .unwrap();
    }

    #[test]
    fn a_conversation_is_read_and_changed_rows_come_again() {
        let dir = tempfile::tempdir().unwrap();
        let (db, located) = database(dir.path());
        message(
            &db,
            "msg_1",
            "user",
            4,
            100,
            json!({"text": "list files", "files": []}),
        );
        message(
            &db,
            "msg_x",
            "synthetic",
            5,
            100,
            json!({"text": "job done"}),
        );
        message(&db, "msg_2", "assistant", 9, 110, json!({"content": []}));
        part(
            &db,
            "msg_2",
            0,
            "reasoning",
            110,
            json!({"type": "reasoning", "text": "hm"}),
        );
        part(
            &db,
            "msg_2",
            1,
            "text",
            120,
            json!({"type": "text", "text": "Look"}),
        );
        part(
            &db,
            "msg_2",
            2,
            "tool",
            130,
            json!({"type": "tool", "id": "call_1", "name": "shell",
            "state": {"status": "running", "input": {"command": "ls"}}}),
        );
        db.execute(
            "INSERT INTO session_message VALUES ('other', 'ses_2', 'user', 1, 500, 500, '{\"text\":\"elsewhere\"}')",
            [],
        )
        .unwrap();

        let first = read(&located, None, None).unwrap();
        assert!(first.reset && !first.truncated && first.live);
        assert_eq!(first.position, "130");
        let call = TranscriptItem::ToolCall {
            id: "msg_2:2".into(),
            tool_id: "call_1".into(),
            name: "shell".into(),
            summary: "ls".into(),
            input: Some("{\n  \"command\": \"ls\"\n}".into()),
        };
        assert_eq!(
            first.items,
            [
                TranscriptItem::User {
                    id: "msg_1".into(),
                    text: "list files".into()
                },
                TranscriptItem::Assistant {
                    id: "msg_2:1".into(),
                    text: "Look".into()
                },
                call.clone(),
            ]
        );

        // The answer grew and the tool finished: both rows come again, under the same ids.
        part(
            &db,
            "msg_2",
            1,
            "text",
            140,
            json!({"type": "text", "text": "Looking."}),
        );
        part(
            &db,
            "msg_2",
            2,
            "tool",
            150,
            json!({"type": "tool", "id": "call_1", "name": "shell",
            "state": {"status": "completed", "input": {"command": "ls"},
                      "content": [{"type": "text", "text": "a\nb\n"}]}}),
        );
        let next = read(&located, Some(&first.position), None).unwrap();
        assert!(!next.reset);
        assert_eq!(next.position, "150");
        assert_eq!(
            next.items,
            [
                TranscriptItem::Assistant {
                    id: "msg_2:1".into(),
                    text: "Looking.".into()
                },
                call,
                TranscriptItem::ToolResult {
                    id: "msg_2:2:result".into(),
                    tool_id: "call_1".into(),
                    text: "a\nb".into(),
                    is_error: false
                },
            ]
        );

        part(
            &db,
            "msg_2",
            3,
            "tool",
            160,
            json!({"type": "tool", "name": "webfetch",
            "state": {"status": "error", "input": {"url": "https://x"}, "error": {"message": "timeout"}}}),
        );
        let failed = read(&located, Some("160"), None).unwrap();
        assert!(matches!(
            &failed.items[..],
            [TranscriptItem::ToolCall { summary, .. }, TranscriptItem::ToolResult { text, is_error: true, .. }]
                if summary == "https://x" && text == "timeout"
        ));
    }

    #[test]
    fn sessions_are_located_by_the_reported_id() {
        let dir = tempfile::tempdir().unwrap();
        let (_db, located) = database(dir.path());
        let pane = |id: &str| -> AgentPane {
            AgentPane::herdr(serde_json::from_value::<PaneInfo>(json!({
                "pane_id": "w1:p1", "terminal_id": "t", "workspace_id": "w1", "tab_id": "w1:t1",
                "focused": false, "agent_status": "idle", "revision": 0, "agent": "opencode",
                "agent_session": {"source": "plugin", "agent": "opencode", "kind": "id", "value": id},
            }))
            .unwrap())
        };
        assert_eq!(locate(&located.path, &pane("ses_1")).unwrap(), located);
        assert!(matches!(
            locate(&located.path, &pane("ses_9")),
            Err(TranscriptError::NotFound)
        ));
        assert!(matches!(
            locate(&dir.path().join("missing.db"), &pane("ses_1")),
            Err(TranscriptError::NotFound)
        ));
    }

    #[test]
    fn without_a_reported_id_the_terminal_title_then_the_time_finds_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (db, located) = database(dir.path());
        let started = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let ms = 1_000_000;
        for (id, parent, directory, title, updated) in [
            ("ses_old", None, "/work/api", "Fix the login", ms - 60_000),
            ("ses_new", None, "/work/api", "Something else", ms + 5_000),
            (
                "ses_sub",
                Some("ses_new"),
                "/work/api",
                "Sub-agent",
                ms + 9_000,
            ),
            (
                "ses_elsewhere",
                None,
                "/work/web",
                "Fix the login",
                ms + 9_000,
            ),
        ] {
            db.execute(
                "INSERT INTO session_v2 (id, parent_id, directory, title, time_updated)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, parent, directory, title, updated],
            )
            .unwrap();
        }
        let pane = |title: Option<&str>| AgentPane {
            pane_id: "t1".into(),
            agent: Some("opencode".into()),
            foreground_cwd: Some("/work/api".into()),
            title: title.map(str::to_owned),
            ..AgentPane::default()
        };
        let process = Process {
            started: Some(started),
            open: vec![],
        };
        let found = |title| {
            super::locate(&located.path, &pane(title), &process)
                .unwrap()
                .session
        };
        // An old session opened again: its title is on screen.
        assert_eq!(found(Some("OC | Fix the login")), "ses_old");
        // No title (or a stale one): the session of this directory written since the start.
        assert_eq!(found(None), "ses_new");
        assert_eq!(found(Some("OC | Renamed")), "ses_new");
        // Started after every session of the directory: none is its own yet.
        let later = Process {
            started: Some(started + std::time::Duration::from_secs(60)),
            open: vec![],
        };
        assert!(super::locate(&located.path, &pane(None), &later).is_err());
    }
}
