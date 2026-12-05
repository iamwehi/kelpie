//! Claude Code's transcripts: `<config>/projects/<directory>/<session id>.jsonl`, one JSON object
//! per line, appended as the conversation goes.
//!
//! Of the many line types only `user` and `assistant` matter here. Their `message.content` is a
//! string or a list of blocks (`text`, `tool_use`, `tool_result`, ...), as in the Messages API.
//! The format is not documented and has changed between versions, so every field is optional
//! and anything unexpected is skipped.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use kelpie_herdr::{
    Client,
    generated::success_response::{AgentSessionRefKind, PaneInfo},
};
use kelpie_proto::{MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptItem};
use serde::Deserialize;
use serde_json::Value;

use super::{
    Located, Page, TranscriptError, clip, content_text, file_inside, is_session_id, tool_call,
};

/// How far back the first read of a long transcript goes. Most of a transcript is bookkeeping,
/// so this is far more bytes than the items it yields.
const MAX_INITIAL_BYTES: u64 = 16 * 1024 * 1024;
/// Most bytes parsed per request; the rest comes with the next one.
const MAX_READ_BYTES: u64 = 32 * 1024 * 1024;

/// User entries starting like this were written by Claude Code, not by the user.
const MACHINE_PREFIXES: &[&str] = &[
    "<local-command-",
    "<system-reminder",
    "<task-notification",
    "<bash-std",
    "<user-prompt-submit-hook",
];

/// `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(super) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))
}

/// Finds the transcript of the Claude Code session in `pane`.
///
/// herdr knows the session when its Claude integration is installed (`agent_session`: an id or
/// the transcript's path). Otherwise Claude Code's own `sessions/<pid>.json` names the session of
/// each running process, and herdr knows the pane's processes.
pub(super) async fn locate(
    herdr: &Client,
    dir: &Path,
    pane: &PaneInfo,
) -> Result<Located, TranscriptError> {
    let mut pids = Vec::new();
    if pane.agent_session.is_none() {
        let info = herdr.pane_process_info(&pane.pane_id).await?;
        pids = info.foreground_processes.iter().map(|p| p.pid).collect();
    }
    let dir = dir.to_owned();
    let session = pane.agent_session.clone();
    let directories: Vec<String> = [&pane.foreground_cwd, &pane.cwd]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    tokio::task::spawn_blocking(move || {
        if let Some(session) = session {
            return match session.kind {
                AgentSessionRefKind::Path => {
                    file_inside(&dir.join("projects"), Path::new(&session.value))
                }
                AgentSessionRefKind::Id => by_id(&dir, &session.value, &directories),
            }
            .ok_or(TranscriptError::NotFound);
        }
        pids.iter()
            .filter_map(|pid| session_of_process(&dir, *pid))
            .find_map(|(id, cwd)| {
                let mut hints = vec![cwd];
                hints.extend(directories.iter().cloned());
                by_id(&dir, &id, &hints)
            })
            .ok_or(TranscriptError::NotFound)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// A transcript named by its session id: in the project directory of one of `directories` (the
/// usual case), else wherever it is.
fn by_id(dir: &Path, id: &str, directories: &[String]) -> Option<Located> {
    if !is_session_id(id) {
        return None;
    }
    let projects = dir.join("projects");
    let file = format!("{id}.jsonl");
    let found = |path: PathBuf| {
        path.is_file().then(|| Located {
            session: id.to_owned(),
            path,
        })
    };
    directories
        .iter()
        .find_map(|cwd| found(projects.join(project_dir(cwd)).join(&file)))
        .or_else(|| {
            fs::read_dir(&projects)
                .ok()?
                .flatten()
                .find_map(|entry| found(entry.path().join(&file)))
        })
}

/// Session id and working directory of the Claude Code process `pid`, from `sessions/<pid>.json`.
fn session_of_process(dir: &Path, pid: u32) -> Option<(String, String)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SessionFile {
        session_id: String,
        #[serde(default)]
        cwd: String,
    }
    let text = fs::read(dir.join("sessions").join(format!("{pid}.json"))).ok()?;
    let file: SessionFile = serde_json::from_slice(&text).ok()?;
    Some((file.session_id, file.cwd))
}

/// Claude Code's directory name for the project at `cwd`: every character that is not an ASCII
/// letter or digit becomes `-`.
fn project_dir(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_compact_summary: bool,
}

#[derive(Deserialize)]
struct Entry {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: Content,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Value>),
}

/// Reads what follows `position` (a byte offset) in the transcript, or its recent part.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    _branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    Ok(read_file(
        &located.path,
        position.and_then(|p| p.parse().ok()),
    )?)
}

/// Parses the complete lines of `path` from offset `from` (or, without a usable offset, its last
/// [`MAX_INITIAL_BYTES`]).
fn read_file(path: &Path, from: Option<u64>) -> io::Result<Page> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // An offset past the end means the file was replaced: start over.
    let from = from.filter(|offset| *offset <= len);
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
        parse_line(&line, end, &mut items);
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

/// Appends the items of one transcript line (which starts at `offset`) to `out`.
fn parse_line(line: &[u8], offset: u64, out: &mut Vec<TranscriptItem>) {
    // Most lines are bookkeeping, some of them large: look at the type before anything else.
    let Ok(head) = serde_json::from_slice::<Head<'_>>(line) else {
        return;
    };
    let from_user = match head.kind {
        "user" => true,
        "assistant" => false,
        _ => return,
    };
    // Sidechains are subagents' conversations; meta and summary entries were not typed by anyone.
    if head.is_sidechain || head.is_meta || head.is_compact_summary {
        return;
    }
    let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
        return;
    };
    let blocks = match entry.message.content {
        Content::Text(text) => vec![serde_json::json!({"type": "text", "text": text})],
        Content::Blocks(blocks) => blocks,
    };
    for (index, block) in blocks.iter().enumerate() {
        let id = format!("{offset}:{index}");
        let text = |key: &str| block.get(key).and_then(Value::as_str);
        let item =
            match (text("type"), from_user) {
                (Some("text"), true) => text("text")
                    .and_then(user_text)
                    .map(|text| TranscriptItem::User { id, text }),
                (Some("image"), true) => Some(TranscriptItem::User {
                    id,
                    text: "[image]".to_owned(),
                }),
                (Some("text"), false) => text("text").filter(|t| !t.trim().is_empty()).map(|t| {
                    TranscriptItem::Assistant {
                        id,
                        text: clip(t, MAX_TRANSCRIPT_TEXT),
                    }
                }),
                (Some("tool_use"), false) => Some(tool_call(
                    id,
                    text("id").unwrap_or_default(),
                    text("name").unwrap_or("tool"),
                    block.get("input"),
                )),
                (Some("tool_result"), true) => Some(TranscriptItem::ToolResult {
                    id,
                    tool_id: text("tool_use_id").unwrap_or_default().to_owned(),
                    text: clip(
                        content_text(block.get("content")).trim(),
                        MAX_TRANSCRIPT_TOOL_TEXT,
                    ),
                    is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                }),
                // Thinking, and whatever comes later.
                _ => None,
            };
        out.extend(item);
    }
}

/// What the user typed, or `None` for text Claude Code put in the user's turn itself.
fn user_text(raw: &str) -> Option<String> {
    let text = raw.trim();
    // A slash command: `<command-name>/clear</command-name> ... <command-args>...</command-args>`.
    if let Some(name) = between(text, "<command-name>", "</command-name>") {
        let args = between(text, "<command-args>", "</command-args>").unwrap_or_default();
        return Some(format!("{} {}", name.trim(), args.trim()).trim().to_owned());
    }
    if let Some(command) = between(text, "<bash-input>", "</bash-input>") {
        return Some(format!("! {}", command.trim()));
    }
    if text.is_empty() || MACHINE_PREFIXES.iter().any(|p| text.starts_with(p)) {
        return None;
    }
    Some(clip(text, MAX_TRANSCRIPT_TEXT))
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let rest = &text[text.find(open)? + open.len()..];
    Some(&rest[..rest.find(close)?])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(lines: &[Value]) -> Vec<TranscriptItem> {
        let mut out = Vec::new();
        for (n, line) in lines.iter().enumerate() {
            parse_line(line.to_string().as_bytes(), n as u64 * 100, &mut out);
        }
        out
    }

    fn user(content: Value) -> Value {
        json!({"type": "user", "uuid": "u", "isSidechain": false, "message": {"role": "user", "content": content}})
    }

    fn assistant(content: Value) -> Value {
        json!({"type": "assistant", "uuid": "a", "message": {"role": "assistant", "content": content}})
    }

    #[test]
    fn a_turn_becomes_user_assistant_and_tool_items() {
        let items = parse(&[
            user(json!("list the files")),
            assistant(json!([{"type": "thinking", "thinking": "hm", "signature": "s"}])),
            assistant(json!([{"type": "text", "text": "Looking."}])),
            assistant(json!([{"type": "tool_use", "id": "t1", "name": "Bash",
                "input": {"command": "\nls -la\necho done", "description": "List files"}}])),
            user(json!([{"type": "tool_result", "tool_use_id": "t1", "content": "a\nb\n"}])),
            user(
                json!([{"type": "tool_result", "tool_use_id": "t2", "is_error": true,
                "content": [{"type": "text", "text": "denied"}, {"type": "image", "source": {}}]}]),
            ),
            assistant(json!([{"type": "text", "text": "Two files: **a** and b."}])),
        ]);
        assert_eq!(
            items,
            [
                TranscriptItem::User {
                    id: "0:0".into(),
                    text: "list the files".into()
                },
                TranscriptItem::Assistant {
                    id: "200:0".into(),
                    text: "Looking.".into()
                },
                TranscriptItem::ToolCall {
                    id: "300:0".into(),
                    tool_id: "t1".into(),
                    name: "Bash".into(),
                    summary: "ls -la".into(),
                    input: Some(
                        "{\n  \"command\": \"\\nls -la\\necho done\",\n  \"description\": \"List files\"\n}".into()
                    ),
                },
                TranscriptItem::ToolResult {
                    id: "400:0".into(),
                    tool_id: "t1".into(),
                    text: "a\nb".into(),
                    is_error: false
                },
                TranscriptItem::ToolResult {
                    id: "500:0".into(),
                    tool_id: "t2".into(),
                    text: "denied\n[image]".into(),
                    is_error: true
                },
                TranscriptItem::Assistant {
                    id: "600:0".into(),
                    text: "Two files: **a** and b.".into()
                },
            ]
        );
    }

    #[test]
    fn bookkeeping_and_machine_written_entries_are_skipped() {
        let mut meta = user(json!("Caveat: generated by a command"));
        meta["isMeta"] = json!(true);
        let mut sidechain = assistant(json!([{"type": "text", "text": "subagent"}]));
        sidechain["isSidechain"] = json!(true);
        let mut summary = user(json!("This session is being continued..."));
        summary["isCompactSummary"] = json!(true);
        let items = parse(&[
            json!({"type": "api-request-blob", "message": {"content": [{"type": "text", "text": "x"}]}}),
            json!({"type": "file-history-snapshot", "snapshot": {}}),
            meta,
            sidechain,
            summary,
            user(json!("<local-command-stdout>ok</local-command-stdout>")),
            user(json!([{"type": "text", "text": "<system-reminder>be nice</system-reminder>"}])),
            user(json!(
                "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"
            )),
            user(json!(
                "<command-message>model</command-message><command-name>/model</command-name><command-args>fast</command-args>"
            )),
            user(json!("<bash-input>git status</bash-input>")),
            user(
                json!([{"type": "image", "source": {}}, {"type": "text", "text": " what is this? "}]),
            ),
            assistant(json!([{"type": "hologram"}, {"type": "text", "text": "  "}])),
            json!({"type": "user"}),
            json!({"type": "assistant", "message": {"content": 7}}),
        ]);
        let texts: Vec<&str> = items
            .iter()
            .map(|item| match item {
                TranscriptItem::User { text, .. } => text.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "/clear",
                "/model fast",
                "! git status",
                "[image]",
                "what is this?"
            ]
        );
        let mut out = Vec::new();
        parse_line(b"not json\n", 0, &mut out);
        parse_line(b"{\"type\":\"user\",\"message\":\n", 0, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn long_texts_are_cut_and_summaries_fall_back() {
        let long = "y".repeat(MAX_TRANSCRIPT_TOOL_TEXT + 100);
        let items = parse(&[
            assistant(
                json!([{"type": "tool_use", "id": "t1", "name": "mcp__x__y", "input": {"n": 1}},
                             {"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "/a/b.rs"}},
                             {"type": "tool_use", "id": "t3", "name": "Stop"}]),
            ),
            user(json!([{"type": "tool_result", "tool_use_id": "t1", "content": long}])),
        ]);
        let summaries: Vec<(&str, bool)> = items
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::ToolCall { summary, input, .. } => {
                    Some((summary.as_str(), input.is_some()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(summaries, [("", true), ("/a/b.rs", true), ("", false)]);
        match items.last().unwrap() {
            TranscriptItem::ToolResult { text, .. } => {
                assert_eq!(text.len(), MAX_TRANSCRIPT_TOOL_TEXT + "…".len());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn reads_complete_lines_and_resumes_at_the_position() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = File::create(&path).unwrap();
        let line = |text: &str| format!("{}\n", user(json!(text)));
        let texts = |page: &Page| -> Vec<String> {
            page.items
                .iter()
                .map(|item| match item {
                    TranscriptItem::User { text, .. } => text.clone(),
                    other => panic!("unexpected {other:?}"),
                })
                .collect()
        };
        write!(file, "{}{}", line("one"), line("two")).unwrap();
        let end = file.metadata().unwrap().len();
        write!(file, "{{\"type\":\"user\",\"mess").unwrap();

        let first = read_file(&path, None).unwrap();
        assert_eq!(texts(&first), ["one", "two"]);
        assert_eq!(first.position, end.to_string());
        assert!(first.reset && !first.truncated && first.live);

        let idle = read_file(&path, Some(end)).unwrap();
        assert!(idle.items.is_empty() && !idle.reset);
        assert_eq!(idle.position, first.position);

        file.set_len(end).unwrap();
        file.seek(SeekFrom::Start(end)).unwrap();
        write!(file, "{}", line("three")).unwrap();
        assert_eq!(texts(&read_file(&path, Some(end)).unwrap()), ["three"]);

        // A position past the end (the file was replaced) starts over.
        let replaced = read_file(&path, Some(1 << 40)).unwrap();
        assert!(replaced.reset);
        assert_eq!(texts(&replaced), ["one", "two", "three"]);
    }

    #[test]
    fn a_long_transcript_starts_with_its_recent_part() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = File::create(&path).unwrap();
        let filler = "x".repeat(1024 * 1024);
        for _ in 0..17 {
            writeln!(file, "{filler}").unwrap();
        }
        writeln!(file, "{}", user(json!("recent"))).unwrap();
        let page = read_file(&path, None).unwrap();
        assert!(page.reset && page.truncated);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.position, file.metadata().unwrap().len().to_string());
    }

    #[test]
    fn transcripts_are_found_by_id_and_by_path_inside_the_projects_directory_only() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude");
        let project = dir.join("projects").join("-home-me-my-app");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(dir.join("sessions")).unwrap();
        let id = "0a1b2c3d-0000-4000-8000-000000000001";
        let transcript = project.join(format!("{id}.jsonl"));
        fs::write(&transcript, "").unwrap();
        let outside = home.path().join("secret.jsonl");
        fs::write(&outside, "").unwrap();

        assert_eq!(project_dir("/home/me/my.app"), "-home-me-my-app");
        let by_hint = by_id(&dir, id, &["/home/me/my.app".into()]).unwrap();
        assert_eq!((by_hint.session.as_str(), &by_hint.path), (id, &transcript));
        assert_eq!(
            by_id(&dir, id, &["/elsewhere".into()]).unwrap().path,
            transcript
        );
        assert!(by_id(&dir, "0a1b2c3d-0000-4000-8000-00000000ffff", &[]).is_none());
        assert!(by_id(&dir, "../../secret", &[]).is_none());
        assert!(by_id(&dir, "", &[]).is_none());

        assert_eq!(
            file_inside(&dir.join("projects"), &transcript)
                .unwrap()
                .session,
            id
        );
        assert!(file_inside(&dir.join("projects"), &outside).is_none());
        assert!(
            file_inside(
                &dir.join("projects"),
                &project.join("../../../secret.jsonl")
            )
            .is_none()
        );
        assert!(file_inside(&dir.join("projects"), &project.join("missing.jsonl")).is_none());

        fs::write(
            dir.join("sessions").join("4242.json"),
            json!({"pid": 4242, "sessionId": id, "cwd": "/home/me/my.app"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            session_of_process(&dir, 4242).unwrap(),
            (id.to_owned(), "/home/me/my.app".to_owned())
        );
        assert!(session_of_process(&dir, 1).is_none());
    }
}
