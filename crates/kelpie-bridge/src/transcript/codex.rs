//! Codex's sessions: `<codex home>/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`, one
//! JSON object per line (`timestamp`, `type`, `payload`), appended as the conversation goes.
//!
//! Lines of type `response_item` hold the conversation in the shape of the Responses API:
//! `message` (role `user` or `assistant`, content `input_text` / `output_text`),
//! `function_call` (arguments as a JSON string) and `custom_tool_call` with their
//! `..._output` (paired by `call_id`), `local_shell_call`. The `event_msg` lines repeat the
//! messages and are skipped.
//!
//! Written from Codex's source (`codex-rs/protocol`, `codex-rs/rollout`), not against a file
//! Codex made; anything unexpected is skipped.

use std::{
    fs,
    path::{Path, PathBuf},
};

use kelpie_proto::{MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptItem};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    AgentPane, Located, Page, TranscriptError, clip, content_text, file_inside, first_line,
    modified, newest_written, process::Process, reported_id, reported_path, tail_file, tool_call,
};

/// Length of the time in a rollout's name (`2026-12-05T10-00-00`).
const NAME_TIME: usize = 19;
/// Day directories looked at for a session found by its directory: one running for longer is
/// found by the file it holds open.
const RECENT_DAYS: usize = 31;
/// Codex puts the user's words after this when it adds context of its own before them.
const REQUEST_MARKER: &str = "## My request for Codex:";

/// `$CODEX_HOME`, else `~/.codex`.
pub(super) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
}

/// Finds the rollout of the Codex in `pane`: by the path herdr's Codex integration reports, or
/// by the thread id, which ends the file's name. Without either, by its `process`: the rollout
/// it holds open, else the newest one of its directory written since it started.
pub(super) fn locate(
    dir: &Path,
    pane: &AgentPane,
    process: &Process,
) -> Result<Located, TranscriptError> {
    let sessions = dir.join("sessions");
    if let Some(path) = reported_path(pane) {
        return file_inside(&sessions, path).ok_or(TranscriptError::NotFound);
    }
    let found = match reported_id(pane) {
        Some(id) => days(&sessions)
            .iter()
            .flat_map(|day| entries(day))
            .find(|file| is_rollout_of(file, id)),
        None => by_process(&sessions, pane, process),
    };
    found
        .and_then(|file| file_inside(&sessions, &file))
        .ok_or(TranscriptError::NotFound)
}

/// Year, month and day directories, newest first: a running session is a recent one.
fn days(sessions: &Path) -> Vec<PathBuf> {
    let mut level = vec![sessions.to_owned()];
    for _ in 0..3 {
        level = level.iter().flat_map(|dir| entries(dir)).collect();
    }
    level
}

fn by_process(sessions: &Path, pane: &AgentPane, process: &Process) -> Option<PathBuf> {
    let root = fs::canonicalize(sessions).ok()?;
    if let Some(open) = process.open_inside(&root).find(|file| is_rollout(file)) {
        return Some(open.to_owned());
    }
    let directories: Vec<&str> = pane.directories().collect();
    let written = days(sessions)
        .into_iter()
        .take(RECENT_DAYS)
        .flat_map(|day| entries(&day))
        .filter(|file| is_rollout(file))
        // Before opening any: only the few written since the agent started.
        .filter(|file| modified(file).is_some_and(|time| process.since(time)))
        .filter(|file| {
            first_line(file)
                .and_then(|meta| meta["payload"]["cwd"].as_str().map(str::to_owned))
                .is_some_and(|cwd| directories.contains(&cwd.as_str()))
        });
    newest_written(written, process)
}

fn is_rollout(file: &Path) -> bool {
    file.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
}

/// What is in `dir`, last name first.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    paths.sort_unstable_by(|a, b| b.cmp(a));
    paths
}

/// Whether `file` is named `rollout-<time>-<id>.jsonl` or `rollout-<time>-<id>_<other>.jsonl`.
fn is_rollout_of(file: &Path, id: &str) -> bool {
    file.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".jsonl"))
        .and_then(|name| name.strip_prefix("rollout-"))
        .and_then(|name| name.get(NAME_TIME + 1..))
        .is_some_and(|thread| thread == id || thread.split('_').next() == Some(id))
}

/// Reads what follows `position` (a byte offset) in the rollout, or its recent part.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    _branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    Ok(tail_file(&located.path, position, parse_line)?)
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: Value,
}

/// Appends the items of one rollout line (which starts at `offset`) to `out`.
fn parse_line(line: &[u8], offset: u64, out: &mut Vec<TranscriptItem>) {
    let Ok(line) = serde_json::from_slice::<Line>(line) else {
        return;
    };
    if line.kind != "response_item" {
        return;
    }
    response_item(&line.payload, format!("{offset}:0"), out);
}

/// Appends the item of one Responses API item (a message, a tool call or its output), with the
/// id `id`.
pub(super) fn response_item(item: &Value, id: String, out: &mut Vec<TranscriptItem>) {
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    let call_id = text("call_id").unwrap_or_default();
    match text("type") {
        Some("message") => {
            let content = item.get("content").and_then(Value::as_array);
            let said: Vec<&str> = content
                .into_iter()
                .flatten()
                .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text") => block.get("text").and_then(Value::as_str),
                    Some("input_image") => Some("[image]"),
                    _ => None,
                })
                .collect();
            let said = said.join("\n");
            match text("role") {
                Some("user") => {
                    out.extend(user_text(&said).map(|text| TranscriptItem::User { id, text }))
                }
                Some("assistant") if !said.trim().is_empty() => {
                    out.push(TranscriptItem::Assistant {
                        id,
                        text: clip(&said, MAX_TRANSCRIPT_TEXT),
                    });
                }
                // Developer and system messages.
                _ => {}
            }
        }
        Some("function_call") => {
            // Arguments are JSON in a string; shown as they are when they do not parse.
            let raw = text("arguments").unwrap_or_default();
            let mut arguments =
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()));
            flatten_command(&mut arguments);
            out.push(tool_call(
                id,
                call_id,
                text("name").unwrap_or("tool"),
                Some(&arguments),
            ));
        }
        Some("custom_tool_call") => {
            let input = text("input").unwrap_or_default();
            // A patch names the files it touches: "*** Update File: src/lib.rs".
            let target = input
                .lines()
                .filter_map(|line| line.strip_prefix("*** "))
                .find(|line| !line.starts_with("Begin Patch"));
            let input = match target {
                Some(target) => json!({"description": target, "input": input}),
                None => json!({"input": input}),
            };
            out.push(tool_call(
                id,
                call_id,
                text("name").unwrap_or("tool"),
                Some(&input),
            ));
        }
        Some("local_shell_call") => {
            let mut action = item.get("action").cloned().unwrap_or(Value::Null);
            flatten_command(&mut action);
            out.push(tool_call(id, call_id, "shell", Some(&action)));
        }
        Some("function_call_output" | "custom_tool_call_output") => {
            let (output, is_error) = output_text(item.get("output"));
            out.push(TranscriptItem::ToolResult {
                id,
                tool_id: call_id.to_owned(),
                text: clip(output.trim(), MAX_TRANSCRIPT_TOOL_TEXT),
                is_error,
            });
        }
        // Reasoning, web searches, and whatever comes later.
        _ => {}
    }
}

/// What the user typed, or `None` for context Codex put in the user's turn itself (blocks like
/// `<environment_context>...</environment_context>`).
fn user_text(raw: &str) -> Option<String> {
    let text = match raw.split_once(REQUEST_MARKER) {
        Some((_, request)) => request.trim(),
        None => raw.trim(),
    };
    let written_by_codex = text.starts_with('<') && text.ends_with('>');
    (!text.is_empty() && !written_by_codex).then(|| clip(text, MAX_TRANSCRIPT_TEXT))
}

/// Makes a `command` given as arguments (`["bash", "-lc", "ls"]`) one string, so it reads as a
/// command line: the script alone when a shell is asked to run one.
fn flatten_command(input: &mut Value) {
    let Some(command) = input.get_mut("command") else {
        return;
    };
    let Some(words) = command.as_array() else {
        return;
    };
    let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
    let line = match words[..] {
        [_, "-c" | "-lc", script] => script.to_owned(),
        _ => words.join(" "),
    };
    *command = Value::String(line);
}

/// A tool's output and whether it failed. Outputs are text, content blocks, or (older versions)
/// JSON in a string: `{"output": "...", "metadata": {"exit_code": 1}}`.
fn output_text(output: Option<&Value>) -> (String, bool) {
    match output {
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(wrapped)) if wrapped.get("output").is_some_and(Value::is_string) => {
                let failed = wrapped
                    .get("metadata")
                    .and_then(|metadata| metadata.get("exit_code"))
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0);
                (
                    wrapped["output"].as_str().unwrap_or_default().to_owned(),
                    failed,
                )
            }
            _ => (text.clone(), false),
        },
        Some(Value::Array(blocks)) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect();
            (texts.join("\n"), false)
        }
        Some(Value::Object(payload)) => (
            content_text(payload.get("content")),
            payload.get("success").and_then(Value::as_bool) == Some(false),
        ),
        _ => (String::new(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As herdr reports sessions: no process to look at.
    fn locate(dir: &Path, pane: &AgentPane) -> Result<Located, TranscriptError> {
        super::locate(dir, pane, &Process::default())
    }
    use kelpie_herdr::generated::success_response::PaneInfo;

    fn parse(payloads: &[Value]) -> Vec<TranscriptItem> {
        let mut out = Vec::new();
        for (n, payload) in payloads.iter().enumerate() {
            let line = json!({"timestamp": "2026-12-05T10:00:00.000Z", "type": "response_item", "payload": payload});
            parse_line(line.to_string().as_bytes(), n as u64 * 100, &mut out);
        }
        out
    }

    fn message(role: &str, kind: &str, text: &str) -> Value {
        json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
    }

    #[test]
    fn a_turn_becomes_user_assistant_and_tool_items() {
        let items = parse(&[
            message("developer", "input_text", "<permissions>...</permissions>"),
            message(
                "user",
                "input_text",
                "<environment_context>\n  <cwd>/w</cwd>\n</environment_context>",
            ),
            message("user", "input_text", "list the files"),
            json!({"type": "reasoning", "summary": [], "encrypted_content": "x"}),
            json!({"type": "function_call", "name": "shell", "call_id": "c1",
                   "arguments": "{\"command\":[\"bash\",\"-lc\",\"ls -la\"],\"workdir\":\"/w\"}"}),
            json!({"type": "function_call_output", "call_id": "c1",
                   "output": "{\"output\":\"a\\nb\\n\",\"metadata\":{\"exit_code\":0}}"}),
            json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "c2",
                   "input": "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-a\n+b\n*** End Patch"}),
            json!({"type": "custom_tool_call_output", "call_id": "c2", "output": "Done"}),
            message(
                "assistant",
                "output_text",
                "Two files, and I fixed **lib.rs**.",
            ),
        ]);
        assert_eq!(
            items,
            [
                TranscriptItem::User {
                    id: "200:0".into(),
                    text: "list the files".into()
                },
                TranscriptItem::ToolCall {
                    id: "400:0".into(),
                    tool_id: "c1".into(),
                    name: "shell".into(),
                    summary: "ls -la".into(),
                    input: Some("{\n  \"command\": \"ls -la\",\n  \"workdir\": \"/w\"\n}".into()),
                },
                TranscriptItem::ToolResult {
                    id: "500:0".into(),
                    tool_id: "c1".into(),
                    text: "a\nb".into(),
                    is_error: false
                },
                TranscriptItem::ToolCall {
                    id: "600:0".into(),
                    tool_id: "c2".into(),
                    name: "apply_patch".into(),
                    summary: "Update File: src/lib.rs".into(),
                    input: Some(
                        "{\n  \"description\": \"Update File: src/lib.rs\",\n  \"input\": \"*** Begin Patch\\n*** Update File: src/lib.rs\\n@@\\n-a\\n+b\\n*** End Patch\"\n}".into()
                    ),
                },
                TranscriptItem::ToolResult {
                    id: "700:0".into(),
                    tool_id: "c2".into(),
                    text: "Done".into(),
                    is_error: false
                },
                TranscriptItem::Assistant {
                    id: "800:0".into(),
                    text: "Two files, and I fixed **lib.rs**.".into()
                },
            ]
        );
    }

    #[test]
    fn other_lines_are_skipped_and_outputs_come_in_several_shapes() {
        let mut out = Vec::new();
        for line in [
            json!({"type": "session_meta", "payload": {"id": "t", "cwd": "/w"}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "list the files"}}),
            json!({"type": "turn_context", "payload": {}}),
            json!({"type": "response_item"}),
        ] {
            parse_line(line.to_string().as_bytes(), 0, &mut out);
        }
        parse_line(b"not json\n", 0, &mut out);
        assert!(out.is_empty());

        let items = parse(&[
            message(
                "user",
                "input_text",
                &format!("<context>x</context>\n{REQUEST_MARKER}\n fix it "),
            ),
            json!({"type": "function_call", "name": "exec_command", "call_id": "c1", "arguments": "{\"cmd\": \"ls\""}),
            json!({"type": "local_shell_call", "call_id": "c2", "status": "completed",
                   "action": {"type": "exec", "command": ["git", "status"]}}),
            json!({"type": "function_call_output", "call_id": "c1",
                   "output": "{\"output\":\"boom\",\"metadata\":{\"exit_code\":2}}"}),
            json!({"type": "function_call_output", "call_id": "c2",
                   "output": [{"type": "input_text", "text": "clean"}]}),
            json!({"type": "function_call_output", "call_id": "c3",
                   "output": {"content": "denied", "success": false}}),
        ]);
        assert!(matches!(&items[0], TranscriptItem::User { text, .. } if text == "fix it"));
        assert!(
            matches!(&items[1], TranscriptItem::ToolCall { summary, input: Some(input), .. }
                if summary.is_empty() && input.contains("cmd"))
        );
        assert!(
            matches!(&items[2], TranscriptItem::ToolCall { name, summary, .. }
            if name == "shell" && summary == "git status")
        );
        let results: Vec<(&str, bool)> = items[3..]
            .iter()
            .map(|item| match item {
                TranscriptItem::ToolResult { text, is_error, .. } => (text.as_str(), *is_error),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            results,
            [("boom", true), ("clean", false), ("denied", true)]
        );
    }

    #[test]
    fn rollouts_are_located_by_thread_id_newest_first() {
        let home = tempfile::tempdir().unwrap();
        let id = "5973b6c0-94b8-487b-a530-2aeb6098ae0e";
        let day = |d: &str| {
            let dir = home.path().join("sessions/2026/12").join(d);
            fs::create_dir_all(&dir).unwrap();
            dir
        };
        let old = day("04").join(format!("rollout-2026-12-04T09-00-00-{id}.jsonl"));
        let new = day("05").join(format!("rollout-2026-12-05T10-00-00-{id}_0a1b.jsonl"));
        let other = day("05")
            .join("rollout-2026-12-05T11-00-00-ffffffff-94b8-487b-a530-2aeb6098ae0e.jsonl");
        for file in [&old, &new, &other] {
            fs::write(file, "").unwrap();
        }
        let pane = |kind: &str, value: &str| -> AgentPane {
            AgentPane::herdr(serde_json::from_value::<PaneInfo>(json!({
                "pane_id": "w1:p1", "terminal_id": "t", "workspace_id": "w1", "tab_id": "w1:t1",
                "focused": false, "agent_status": "idle", "revision": 0, "agent": "codex",
                "agent_session": {"source": "hook", "agent": "codex", "kind": kind, "value": value},
            }))
            .unwrap())
        };
        let found = locate(home.path(), &pane("id", id)).unwrap();
        assert_eq!(found.path, fs::canonicalize(&new).unwrap());
        assert_eq!(
            found.session,
            format!("rollout-2026-12-05T10-00-00-{id}_0a1b")
        );
        assert_eq!(
            locate(home.path(), &pane("path", old.to_str().unwrap()))
                .unwrap()
                .path,
            fs::canonicalize(&old).unwrap()
        );
        assert!(locate(home.path(), &pane("id", "0000")).is_err());
        let outside = home.path().join("rollout-x.jsonl");
        fs::write(&outside, "").unwrap();
        assert!(locate(home.path(), &pane("path", outside.to_str().unwrap())).is_err());
    }

    #[test]
    fn without_a_reported_session_the_process_finds_the_rollout() {
        use std::time::{Duration, SystemTime};
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/12/05");
        fs::create_dir_all(&day).unwrap();
        let started = SystemTime::now() - Duration::from_secs(600);
        let rollout = |name: &str, cwd: &str, age: u64| {
            let path = day.join(format!("rollout-2026-12-05T10-00-00-{name}.jsonl"));
            let meta = json!({"type": "session_meta", "payload": {"id": name, "cwd": cwd}});
            fs::write(&path, format!("{meta}\n")).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
            path
        };
        rollout("aaaa", "/work/api", 3_600);
        let mine = rollout("bbbb", "/work/api", 60);
        let newer_elsewhere = rollout("cccc", "/work/web", 5);
        let pane = AgentPane {
            pane_id: "t1".into(),
            agent: Some("codex".into()),
            foreground_cwd: Some("/work/api".into()),
            ..AgentPane::default()
        };
        let found = |process: &Process| super::locate(home.path(), &pane, process).map(|l| l.path);
        let canonical = |p: &Path| fs::canonicalize(p).unwrap();
        let process = Process {
            started: Some(started),
            open: vec![],
        };
        assert_eq!(found(&process).unwrap(), canonical(&mine));
        // The rollout it holds open wins, wherever it is.
        let holding = Process {
            started: Some(started),
            open: vec![canonical(&newer_elsewhere)],
        };
        assert_eq!(found(&holding).unwrap(), canonical(&newer_elsewhere));
        // Just started: the old rollouts of its directory are not its own.
        let fresh = Process {
            started: Some(SystemTime::now()),
            open: vec![],
        };
        assert!(found(&fresh).is_err());
    }
}
