//! pi's sessions: `<agent dir>/sessions/<directory>/<time>_<id>.jsonl`, one entry per line.
//!
//! Entries form a tree through `id` and `parentId`: going back to an earlier point and continuing
//! from there starts a branch and keeps the old one. The conversation pi is on is the path from
//! the root to the last entry written. The file is therefore read whole each time (it holds no
//! bookkeeping, so it stays small), and only the items after what the client has are sent, unless
//! the branch changed.
//!
//! Message entries hold `user`, `assistant` (blocks `text`, `thinking`, `toolCall`),
//! `toolResult` and `bashExecution` messages. Other entry types (model changes, labels,
//! summaries) are links in the tree and show nothing.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use kelpie_proto::{
    MAX_TRANSCRIPT_TEXT, MAX_TRANSCRIPT_TOOL_TEXT, TranscriptBranch, TranscriptItem,
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    AgentPane, Located, Page, TranscriptError, clip, content_text, file_inside, first_line,
    newest_written, process::Process, reported_id, reported_path, tool_call,
};

/// `$PI_CODING_AGENT_DIR`, else `~/.pi/agent`.
pub(super) fn default_dir() -> Option<PathBuf> {
    std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".pi").join("agent")))
}

/// Finds the session file of the pi in `pane`: herdr's pi integration reports its path (or, in
/// other versions, its id, which ends the file's name).
pub(super) fn locate(
    dir: &Path,
    pane: &AgentPane,
    process: &Process,
) -> Result<Located, TranscriptError> {
    let sessions = dir.join("sessions");
    if let Some(path) = reported_path(pane) {
        return file_inside(&sessions, path).ok_or(TranscriptError::NotFound);
    }
    let Some(id) = reported_id(pane) else {
        return by_process(&sessions, pane, process)
            .and_then(|file| file_inside(&sessions, &file))
            .ok_or(TranscriptError::NotFound);
    };
    let suffix = format!("_{id}.jsonl");
    fs::read_dir(&sessions)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|project| fs::read_dir(project.path()).ok())
        .flat_map(|files| files.flatten())
        .find(|file| file.file_name().to_string_lossy().ends_with(&suffix))
        .and_then(|file| file_inside(&sessions, &file.path()))
        .ok_or(TranscriptError::NotFound)
}

/// The session file pi holds open, else the newest one of its directory written since it
/// started.
fn by_process(sessions: &Path, pane: &AgentPane, process: &Process) -> Option<PathBuf> {
    let root = fs::canonicalize(sessions).ok()?;
    if let Some(open) = process
        .open_inside(&root)
        .find(|file| file.extension().is_some_and(|e| e == "jsonl"))
    {
        return Some(open.to_owned());
    }
    pane.directories().find_map(|cwd| {
        let files = fs::read_dir(sessions.join(project_dir(cwd))).ok()?;
        newest_written(
            files
                .flatten()
                .map(|file| file.path())
                .filter(|file| file.extension().is_some_and(|e| e == "jsonl")),
            process,
        )
        // The directory's name loses characters; the header has it whole.
        .filter(|file| first_line(file).is_some_and(|head| head["cwd"] == cwd))
    })
}

/// pi's directory for the sessions started in `cwd`: `/work/api` is `--work-api--`.
fn project_dir(cwd: &str) -> String {
    let path = cwd
        .strip_prefix(['/', '\\'])
        .unwrap_or(cwd)
        .replace(['/', '\\', ':'], "-");
    format!("--{path}--")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    message: Option<Value>,
}

/// Reads the branch pi is on, or the one continuing from the entry `branch`. `position` is
/// `<file length>:<id of the last entry sent>`.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    let text = fs::read(&located.path)?;
    let (seen_len, seen_leaf) = position
        .and_then(|p| p.split_once(':'))
        .map(|(len, leaf)| (len.parse::<usize>().ok(), leaf))
        .unzip();
    if seen_len.flatten() == Some(text.len()) {
        // Nothing was written since: the client is up to date, whatever branch it shows.
        return Ok(Page {
            position: position.unwrap_or_default().to_owned(),
            live: branch.is_none(),
            ..Page::default()
        });
    }
    // The last line may still be being written; `from_slice` then fails and it is left out.
    let entries: Vec<Entry> = text
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Entry>(line).ok())
        .filter(|entry| entry.kind != "session")
        .collect();
    let tree = Tree::new(&entries);
    let last = entries.len().checked_sub(1);
    let leaf = branch
        .and_then(|id| tree.index.get(id).copied())
        .map(|at| tree.latest[at])
        .or(last);
    let path = leaf.map(|leaf| tree.path_to(leaf)).unwrap_or_default();

    // Entries the client already has: all up to the one it saw last, if that is on this path.
    let known = seen_leaf
        .and_then(|id| tree.index.get(id))
        .and_then(|at| path.iter().position(|on_path| on_path == at))
        .map(|at| at + 1);
    let mut items = Vec::new();
    let mut branches = Vec::new();
    let mut fork = None;
    for &at in &path[known.unwrap_or(0)..] {
        let siblings = tree.siblings(at);
        if siblings.len() > 1 {
            fork = Some(siblings);
        }
        let before = items.len();
        entry_items(&entries[at], &mut items);
        // A fork is shown at the first item after it.
        if let (Some(siblings), Some(first)) = (fork, items.get(before)) {
            branches.push(TranscriptBranch {
                item_id: super::item_id(first).unwrap_or_default().to_owned(),
                index: siblings
                    .iter()
                    .position(|s| *s == at_or_ancestor(&tree, siblings, at))
                    .unwrap_or(0) as u32,
                leaves: siblings
                    .iter()
                    .map(|s| entries[tree.latest[*s]].id.clone())
                    .collect(),
            });
            fork = None;
        }
    }
    Ok(Page {
        items,
        position: format!(
            "{}:{}",
            text.len(),
            leaf.map(|leaf| entries[leaf].id.as_str())
                .unwrap_or_default()
        ),
        reset: known.is_none(),
        truncated: false,
        branches,
        live: leaf == last,
    })
}

/// Which of `siblings` the entry `at` is, or descends from (a fork is reported at the first
/// entry after it that shows something, which may be further down).
fn at_or_ancestor(tree: &Tree<'_>, siblings: &[usize], at: usize) -> usize {
    let mut current = Some(at);
    while let Some(entry) = current {
        if siblings.contains(&entry) {
            return entry;
        }
        current = tree.parent[entry];
    }
    at
}

/// The entries as a tree; entries are named by their position in the file.
struct Tree<'a> {
    index: HashMap<&'a str, usize>,
    parent: Vec<Option<usize>>,
    /// Children of each entry, and (last) the entries without a parent; in file order.
    children: Vec<Vec<usize>>,
    /// The entry written last among each entry and its descendants.
    latest: Vec<usize>,
}

impl<'a> Tree<'a> {
    fn new(entries: &'a [Entry]) -> Self {
        let index: HashMap<&str, usize> = entries
            .iter()
            .enumerate()
            .map(|(at, entry)| (entry.id.as_str(), at))
            .collect();
        let mut children = vec![Vec::new(); entries.len() + 1];
        // A parent is always written before its children; anything else is treated as a root.
        let parent: Vec<Option<usize>> = entries
            .iter()
            .enumerate()
            .map(|(at, entry)| {
                let parent = entry
                    .parent_id
                    .as_deref()
                    .and_then(|id| index.get(id).copied())
                    .filter(|parent| *parent < at);
                children[parent.unwrap_or(entries.len())].push(at);
                parent
            })
            .collect();
        let mut latest: Vec<usize> = (0..entries.len()).collect();
        for at in (0..entries.len()).rev() {
            if let Some(parent) = parent[at] {
                latest[parent] = latest[parent].max(latest[at]);
            }
        }
        Self {
            index,
            parent,
            children,
            latest,
        }
    }

    /// Entries from the root to `leaf`.
    fn path_to(&self, leaf: usize) -> Vec<usize> {
        let mut path = vec![leaf];
        while let Some(parent) = self.parent[*path.last().expect("not empty")] {
            path.push(parent);
        }
        path.reverse();
        path
    }

    /// `at` and the other entries continuing from the same parent.
    fn siblings(&self, at: usize) -> &[usize] {
        &self.children[self.parent[at].unwrap_or(self.parent.len())]
    }
}

/// Appends what one entry shows.
fn entry_items(entry: &Entry, out: &mut Vec<TranscriptItem>) {
    let (Some(message), "message") = (&entry.message, entry.kind.as_str()) else {
        return;
    };
    let text = |key: &str| message.get(key).and_then(Value::as_str);
    let id = |index: usize| format!("{}:{index}", entry.id);
    match text("role") {
        Some("user") => {
            let typed = content_text(message.get("content"));
            if !typed.trim().is_empty() {
                out.push(TranscriptItem::User {
                    id: id(0),
                    text: clip(typed.trim(), MAX_TRANSCRIPT_TEXT),
                });
            }
        }
        Some("assistant") => {
            let blocks = message.get("content").and_then(Value::as_array);
            for (index, block) in blocks.into_iter().flatten().enumerate() {
                let field = |key: &str| block.get(key).and_then(Value::as_str);
                match field("type") {
                    Some("text") => {
                        if let Some(answer) = field("text").filter(|t| !t.trim().is_empty()) {
                            out.push(TranscriptItem::Assistant {
                                id: id(index),
                                text: clip(answer, MAX_TRANSCRIPT_TEXT),
                            });
                        }
                    }
                    Some("toolCall") => out.push(tool_call(
                        id(index),
                        field("id").unwrap_or_default(),
                        field("name").unwrap_or("tool"),
                        block.get("arguments"),
                    )),
                    _ => {}
                }
            }
            // A failed request has no content, only the reason.
            if let Some(error) = text("errorMessage").filter(|e| !e.is_empty()) {
                out.push(TranscriptItem::Assistant {
                    id: id(usize::MAX),
                    text: clip(error, MAX_TRANSCRIPT_TEXT),
                });
            }
        }
        Some("toolResult") => out.push(TranscriptItem::ToolResult {
            id: id(0),
            tool_id: text("toolCallId").unwrap_or_default().to_owned(),
            text: clip(
                content_text(message.get("content")).trim(),
                MAX_TRANSCRIPT_TOOL_TEXT,
            ),
            is_error: message.get("isError").and_then(Value::as_bool) == Some(true),
        }),
        // A command the user ran with `!`.
        Some("bashExecution") => {
            let command = serde_json::json!({"command": text("command").unwrap_or_default()});
            out.push(tool_call(id(0), &entry.id, "bash", Some(&command)));
            out.push(TranscriptItem::ToolResult {
                id: id(1),
                tool_id: entry.id.clone(),
                text: clip(
                    text("output").unwrap_or_default().trim(),
                    MAX_TRANSCRIPT_TOOL_TEXT,
                ),
                is_error: message
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use kelpie_herdr::generated::success_response::PaneInfo;
    use std::io::Write;

    use serde_json::json;

    use super::*;

    /// As herdr reports sessions: no process to look at.
    fn locate(dir: &Path, pane: &AgentPane) -> Result<Located, TranscriptError> {
        super::locate(dir, pane, &Process::default())
    }

    struct Session {
        _dir: tempfile::TempDir,
        located: Located,
    }

    impl Session {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("2026-12-05T10-00-00-000Z_abc.jsonl");
            fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type": "session", "id": "abc", "cwd": "/w", "version": 3})
                ),
            )
            .unwrap();
            Self {
                located: Located {
                    session: "s".into(),
                    path,
                },
                _dir: dir,
            }
        }

        fn append(&self, lines: &[Value]) {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&self.located.path)
                .unwrap();
            for line in lines {
                writeln!(file, "{line}").unwrap();
            }
        }

        fn read(&self, position: Option<&str>, branch: Option<&str>) -> Page {
            read(&self.located, position, branch).unwrap()
        }
    }

    fn entry(id: &str, parent: Option<&str>, message: Value) -> Value {
        json!({"type": "message", "id": id, "parentId": parent, "timestamp": "t", "message": message})
    }

    fn user(id: &str, parent: Option<&str>, text: &str) -> Value {
        entry(
            id,
            parent,
            json!({"role": "user", "content": [{"type": "text", "text": text}]}),
        )
    }

    fn assistant(id: &str, parent: &str, text: &str) -> Value {
        entry(
            id,
            Some(parent),
            json!({"role": "assistant", "content": [{"type": "text", "text": text}]}),
        )
    }

    fn texts(page: &Page) -> Vec<&str> {
        page.items
            .iter()
            .map(|item| match item {
                TranscriptItem::User { text, .. } | TranscriptItem::Assistant { text, .. } => {
                    text.as_str()
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn messages_tools_and_shell_commands_become_items() {
        let session = Session::new();
        session.append(&[
            json!({"type": "model_change", "id": "m", "parentId": null, "provider": "p", "modelId": "x"}),
            user("u1", Some("m"), "list files"),
            entry("a1", Some("u1"), json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hm"},
                {"type": "text", "text": "Looking."},
                {"type": "toolCall", "id": "c1", "name": "bash", "arguments": {"command": "ls"}},
            ]})),
            entry("r1", Some("a1"), json!({"role": "toolResult", "toolCallId": "c1", "toolName": "bash",
                "content": [{"type": "text", "text": "a\nb\n"}], "isError": false})),
            entry("b1", Some("r1"), json!({"role": "bashExecution", "command": "false", "output": "", "exitCode": 1})),
            entry("a2", Some("b1"), json!({"role": "assistant", "content": [], "errorMessage": "rate limited"})),
        ]);
        let page = session.read(None, None);
        assert!(page.reset && page.live && page.branches.is_empty());
        assert_eq!(
            page.items,
            [
                TranscriptItem::User {
                    id: "u1:0".into(),
                    text: "list files".into()
                },
                TranscriptItem::Assistant {
                    id: "a1:1".into(),
                    text: "Looking.".into()
                },
                TranscriptItem::ToolCall {
                    id: "a1:2".into(),
                    tool_id: "c1".into(),
                    name: "bash".into(),
                    summary: "ls".into(),
                    input: Some("{\n  \"command\": \"ls\"\n}".into()),
                },
                TranscriptItem::ToolResult {
                    id: "r1:0".into(),
                    tool_id: "c1".into(),
                    text: "a\nb".into(),
                    is_error: false
                },
                TranscriptItem::ToolCall {
                    id: "b1:0".into(),
                    tool_id: "b1".into(),
                    name: "bash".into(),
                    summary: "false".into(),
                    input: Some("{\n  \"command\": \"false\"\n}".into()),
                },
                TranscriptItem::ToolResult {
                    id: "b1:1".into(),
                    tool_id: "b1".into(),
                    text: String::new(),
                    is_error: true
                },
                TranscriptItem::Assistant {
                    id: format!("a2:{}", usize::MAX),
                    text: "rate limited".into()
                },
            ]
        );
    }

    #[test]
    fn only_what_is_new_follows_a_position_and_a_new_branch_starts_over() {
        let session = Session::new();
        session.append(&[user("u1", None, "one"), assistant("a1", "u1", "first")]);
        let first = session.read(None, None);
        assert_eq!(texts(&first), ["one", "first"]);

        let idle = session.read(Some(&first.position), None);
        assert!(idle.items.is_empty() && !idle.reset && idle.live);
        assert_eq!(idle.position, first.position);

        session.append(&[user("u2", Some("a1"), "two")]);
        let next = session.read(Some(&first.position), None);
        assert!(!next.reset);
        assert_eq!(texts(&next), ["two"]);

        // The user went back to the first answer and asked something else: `u2` is abandoned.
        session.append(&[
            user("u3", Some("a1"), "three"),
            assistant("a3", "u3", "third"),
        ]);
        let branched = session.read(Some(&next.position), None);
        assert!(branched.reset && branched.live);
        assert_eq!(texts(&branched), ["one", "first", "three", "third"]);
        assert_eq!(
            branched.branches,
            [TranscriptBranch {
                item_id: "u3:0".into(),
                index: 1,
                leaves: vec!["u2".into(), "a3".into()],
            }]
        );

        // The abandoned branch can still be read; it is not the live one.
        let old = session.read(None, Some("u2"));
        assert!(old.reset && !old.live);
        assert_eq!(texts(&old), ["one", "first", "two"]);
        assert_eq!(old.branches[0].index, 0);
        assert!(
            session
                .read(Some(&old.position), Some("u2"))
                .items
                .is_empty()
        );

        // Asking for the live branch by one of its entries follows it as it grows.
        session.append(&[user("u4", Some("a3"), "four")]);
        let live = session.read(None, Some("a3"));
        assert!(live.live);
        assert_eq!(texts(&live), ["one", "first", "three", "third", "four"]);
        // An unknown branch falls back to the live one.
        assert_eq!(texts(&session.read(None, Some("nope"))).len(), 5);
    }

    #[test]
    fn a_fork_is_shown_at_the_first_item_after_it_and_half_written_lines_wait() {
        let session = Session::new();
        session.append(&[
            user("u1", None, "one"),
            user("u2", Some("u1"), "old"),
            // The other branch starts with an entry that shows nothing.
            json!({"type": "branch_summary", "id": "s", "parentId": "u1", "fromId": "u2", "summary": "..."}),
            user("u3", Some("s"), "new"),
        ]);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session.located.path)
            .unwrap();
        write!(file, "{{\"type\":\"message\",\"id\":\"u4\",\"paren").unwrap();
        let page = session.read(None, None);
        assert_eq!(texts(&page), ["one", "new"]);
        assert_eq!(
            page.branches,
            [TranscriptBranch {
                item_id: "u3:0".into(),
                index: 1,
                leaves: vec!["u2".into(), "u3".into()],
            }]
        );
    }

    #[test]
    fn sessions_are_located_inside_the_sessions_directory() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("sessions").join("--work-api--");
        fs::create_dir_all(&project).unwrap();
        let file = project.join("2026-12-05T10-00-00-000Z_0a1b-2c.jsonl");
        fs::write(&file, "").unwrap();
        let pane = |kind: &str, value: &str| -> AgentPane {
            AgentPane::herdr(serde_json::from_value::<PaneInfo>(json!({
                "pane_id": "w1:p1", "terminal_id": "t", "workspace_id": "w1", "tab_id": "w1:t1",
                "focused": false, "agent_status": "idle", "revision": 0, "agent": "pi",
                "agent_session": {"source": "hook", "agent": "pi", "kind": kind, "value": value},
            }))
            .unwrap())
        };
        let by_path = locate(home.path(), &pane("path", file.to_str().unwrap())).unwrap();
        assert_eq!(by_path.session, "2026-12-05T10-00-00-000Z_0a1b-2c");
        assert_eq!(
            locate(home.path(), &pane("id", "0a1b-2c")).unwrap(),
            by_path
        );
        assert!(locate(home.path(), &pane("id", "ffff")).is_err());
        let outside = home.path().join("x.jsonl");
        fs::write(&outside, "").unwrap();
        assert!(locate(home.path(), &pane("path", outside.to_str().unwrap())).is_err());
    }

    #[test]
    fn without_a_reported_session_the_process_finds_the_file() {
        use std::time::{Duration, SystemTime};
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("sessions").join(project_dir("/work/api"));
        fs::create_dir_all(&project).unwrap();
        let write = |name: &str, cwd: &str, age: u64| {
            let path = project.join(format!("2026-12-05T10-00-00-000Z_{name}.jsonl"));
            let head = json!({"type": "session", "id": name, "cwd": cwd});
            fs::write(&path, format!("{head}\n")).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
            path
        };
        write("old", "/work/api", 3_600);
        let mine = write("mine", "/work/api", 30);
        let pane = AgentPane {
            pane_id: "t1".into(),
            agent: Some("pi".into()),
            foreground_cwd: Some("/work/api".into()),
            ..AgentPane::default()
        };
        let process = Process {
            started: Some(SystemTime::now() - Duration::from_secs(600)),
            open: vec![],
        };
        let found = super::locate(home.path(), &pane, &process).unwrap();
        assert_eq!(found.session, "2026-12-05T10-00-00-000Z_mine");
        assert_eq!(found.path, fs::canonicalize(&mine).unwrap());
        // `/work-api` shares the directory name; its header tells them apart.
        let other = AgentPane {
            foreground_cwd: Some("/work-api".into()),
            ..pane.clone()
        };
        assert!(super::locate(home.path(), &other, &process).is_err());
        assert_eq!(
            project_dir("/Users/ann/projects/kao"),
            "--Users-ann-projects-kao--"
        );
    }
}
