//! Agents' conversations as structured items (`GET /v1/panes/{id}/transcript`).
//!
//! The bridge does not parse the terminal. It reads the transcript file the agent itself keeps,
//! through an adapter per agent kind (only [`claude`] so far), and turns it into
//! [`kelpie_proto::TranscriptItem`]s. Which file belongs to a pane comes from herdr
//! (`agent_session`, reported by herdr's agent integration) or from the agent's own bookkeeping.
//! When there is no adapter or no file, the request fails with 404 and the app shows the
//! terminal instead.
//!
//! Transcript formats are internal to the agents and change: adapters skip whatever they do not
//! understand rather than fail.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use kelpie_herdr::{CallError, Client};
use kelpie_proto::{MAX_TRANSCRIPT_ITEMS, Transcript, TranscriptItem};

use crate::config::TranscriptsConfig;

pub mod claude;

/// How far back the first read of a long transcript goes. Most of a transcript is bookkeeping,
/// so this is far more bytes than the items it yields.
const MAX_INITIAL_BYTES: u64 = 16 * 1024 * 1024;
/// Most bytes parsed per request; the rest comes with the next one.
const MAX_READ_BYTES: u64 = 32 * 1024 * 1024;

/// Whether the app may read transcripts, and where each agent keeps them.
#[derive(Debug, Clone)]
pub struct TranscriptPolicy {
    /// Claude Code's configuration directory (`~/.claude`); `None`: transcripts are off.
    claude_dir: Option<PathBuf>,
}

impl Default for TranscriptPolicy {
    /// On, reading Claude Code's transcripts from `$CLAUDE_CONFIG_DIR` or `~/.claude`.
    fn default() -> Self {
        Self {
            claude_dir: claude::default_dir(),
        }
    }
}

impl TranscriptPolicy {
    pub fn from_config(config: &TranscriptsConfig) -> Self {
        if config.enabled {
            Self::default()
        } else {
            Self::disabled()
        }
    }

    pub fn disabled() -> Self {
        Self { claude_dir: None }
    }

    /// Transcripts of Claude Code read from `dir` instead of `~/.claude` (tests use their own).
    pub fn with_claude_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            claude_dir: Some(dir.into()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.claude_dir.is_some()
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
    #[error(transparent)]
    Herdr(#[from] CallError),
}

/// A transcript file and the conversation it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located {
    pub(crate) session: String,
    pub(crate) path: PathBuf,
}

/// Reads the transcript of the agent in `pane_id`: what follows the cursor `after`, or the recent
/// conversation when there is no cursor or it belongs to another conversation.
pub(crate) async fn read(
    herdr: &Client,
    policy: &TranscriptPolicy,
    pane_id: &str,
    after: Option<&str>,
) -> Result<Transcript, TranscriptError> {
    let claude_dir = policy.claude_dir.clone().ok_or(TranscriptError::Disabled)?;
    let pane = herdr.pane_get(pane_id).await?;
    let agent = pane.agent.clone().ok_or(TranscriptError::NoAgent)?;
    let located = match agent.as_str() {
        "claude" => claude::locate(herdr, &claude_dir, &pane).await?,
        _ => return Err(TranscriptError::Unsupported(agent)),
    };
    let from = after
        .and_then(|cursor| cursor.rsplit_once(':'))
        .filter(|(session, _)| *session == located.session)
        .and_then(|(_, offset)| offset.parse::<u64>().ok());
    let path = located.path.clone();
    let chunk = tokio::task::spawn_blocking(move || read_file(&path, from, claude::parse_line))
        .await
        .map_err(io::Error::other)??;
    // Never log the path (it names the project) or any content.
    tracing::debug!(pane = %pane_id, items = chunk.items.len(), reset = chunk.reset, "transcript");
    Ok(Transcript {
        pane_id: pane.pane_id,
        agent,
        cursor: format!("{}:{}", located.session, chunk.end),
        session: located.session,
        items: chunk.items,
        reset: chunk.reset,
        truncated: chunk.truncated,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct Chunk {
    items: Vec<TranscriptItem>,
    /// Offset after the last complete line read.
    end: u64,
    reset: bool,
    truncated: bool,
}

/// Parses the complete lines of `path` from offset `from` (or, without a usable offset, its last
/// [`MAX_INITIAL_BYTES`]). `parse` gets a line and its offset, and appends the items it holds.
fn read_file(
    path: &Path,
    from: Option<u64>,
    parse: fn(&[u8], u64, &mut Vec<TranscriptItem>),
) -> io::Result<Chunk> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // An offset past the end means the file was replaced: start over.
    let from = from.filter(|offset| *offset <= len);
    let reset = from.is_none();
    let mut start = from.unwrap_or_else(|| len.saturating_sub(MAX_INITIAL_BYTES));
    let mut truncated = reset && start > 0;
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
    if reset && items.len() > MAX_TRANSCRIPT_ITEMS {
        items.drain(..items.len() - MAX_TRANSCRIPT_ITEMS);
        truncated = true;
    }
    Ok(Chunk {
        items,
        end,
        reset,
        truncated,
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

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn numbered(line: &[u8], offset: u64, out: &mut Vec<TranscriptItem>) {
        out.push(TranscriptItem::User {
            id: offset.to_string(),
            text: String::from_utf8_lossy(line).trim().to_owned(),
        });
    }

    fn texts(chunk: &Chunk) -> Vec<&str> {
        chunk
            .items
            .iter()
            .map(|item| match item {
                TranscriptItem::User { text, .. } => text.as_str(),
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn reads_complete_lines_and_resumes_at_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = File::create(&path).unwrap();
        write!(file, "one\ntwo\nthr").unwrap();

        let first = read_file(&path, None, numbered).unwrap();
        assert_eq!(texts(&first), ["one", "two"]);
        assert_eq!((first.end, first.reset, first.truncated), (8, true, false));

        let idle = read_file(&path, Some(first.end), numbered).unwrap();
        assert!(idle.items.is_empty() && !idle.reset);
        assert_eq!(idle.end, 8);

        writeln!(file, "ee").unwrap();
        let next = read_file(&path, Some(first.end), numbered).unwrap();
        assert_eq!(texts(&next), ["three"]);
        assert_eq!(next.end, 14);

        // A cursor past the end (the file was replaced) starts over.
        let replaced = read_file(&path, Some(99), numbered).unwrap();
        assert!(replaced.reset);
        assert_eq!(texts(&replaced), ["one", "two", "three"]);
    }

    #[test]
    fn a_long_transcript_starts_with_its_recent_part() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut file = File::create(&path).unwrap();
        let filler = "x".repeat(1024 * 1024);
        for _ in 0..17 {
            writeln!(file, "{filler}").unwrap();
        }
        for n in 0..MAX_TRANSCRIPT_ITEMS + 10 {
            writeln!(file, "{n}").unwrap();
        }
        let chunk = read_file(&path, None, numbered).unwrap();
        assert!(chunk.reset && chunk.truncated);
        assert_eq!(chunk.items.len(), MAX_TRANSCRIPT_ITEMS);
        assert_eq!(texts(&chunk)[0], "10");
        assert_eq!(chunk.end, file.metadata().unwrap().len());
    }

    #[test]
    fn clip_respects_character_boundaries() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "abc…");
        assert_eq!(clip("aé", 2), "a…");
    }
}
