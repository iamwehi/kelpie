//! nanocode's conversations: its session logs (see [`crate::nanocode`] for the format).
//!
//! The conversation of a pane is the session its nanocode process owns. Messages are in the shape
//! of the API of the session's harness: content blocks of the Messages API (Claude), else items
//! of the Responses API (Codex). A message's key names its content, so a position is the count
//! of messages read and the key of the last one: when the conversation no longer starts with
//! what was read (it was compacted, say), the next read starts over.

use std::path::{Path, PathBuf};

use kelpie_proto::{MAX_TRANSCRIPT_ITEMS, MAX_TRANSCRIPT_TEXT, TranscriptItem};
use serde_json::Value;

use super::{AgentPane, Located, Page, TranscriptError, claude, clip, codex, is_session_id};
use crate::nanocode::{self, SessionFile};

/// nanocode's home.
pub(super) fn default_dir() -> Option<PathBuf> {
    nanocode::default_home()
}

/// The session owned by the nanocode process in `pane` (its `.owner` file names it: no need to
/// look at what the process has open).
pub(super) fn locate(home: &Path, pane: &AgentPane) -> Result<Located, TranscriptError> {
    let pids = pane.pids.as_deref().unwrap_or_default();
    let session = nanocode::session_of(home, pids).ok_or(TranscriptError::NotFound)?;
    Ok(Located {
        session: session.id,
        path: session.path,
    })
}

/// Reads the messages after `position`, or the recent conversation.
pub(super) fn read(
    located: &Located,
    position: Option<&str>,
    _branch: Option<&str>,
) -> Result<Page, TranscriptError> {
    if !is_session_id(&located.session) {
        return Err(TranscriptError::NotFound);
    }
    let session = SessionFile {
        id: located.session.clone(),
        path: located.path.clone(),
    };
    let page = nanocode::conversation(&session, |conversation| {
        let keys = conversation.keys();
        let after = position
            .and_then(parse_position)
            .filter(|(count, last)| {
                *count <= keys.len() && (*count == 0 || keys[*count - 1] == *last)
            })
            .map(|(count, _)| count);
        let reset = after.is_none();
        // Only the recent messages of a whole conversation: each makes at least one item when
        // it makes any, and the rest would be dropped.
        let start = after.unwrap_or_else(|| keys.len().saturating_sub(MAX_TRANSCRIPT_ITEMS));
        let mut items = Vec::new();
        for (index, key) in keys.iter().enumerate().skip(start) {
            if let Some(message) = conversation.message(key) {
                message_items(&message, index, &mut items);
            }
        }
        Page {
            items,
            position: format!("{}/{}", keys.len(), keys.last().map_or("", String::as_str)),
            reset,
            truncated: reset && start > 0,
            branches: Vec::new(),
            live: true,
        }
    })?;
    Ok(page)
}

/// `<count>/<key of the last message>`.
fn parse_position(position: &str) -> Option<(usize, String)> {
    let (count, last) = position.split_once('/')?;
    Some((count.parse().ok()?, last.to_owned()))
}

/// Appends the items of message `index`.
fn message_items(message: &Value, index: usize, out: &mut Vec<TranscriptItem>) {
    // Responses API items carry a `type`; Messages API messages a `role` and `content`.
    if message.get("type").and_then(Value::as_str).is_some() {
        codex::response_item(message, format!("{index}:0"), out);
        return;
    }
    let from_user = message.get("role").and_then(Value::as_str) == Some("user");
    match message.get("content") {
        Some(Value::Array(blocks)) => claude::block_items(blocks, from_user, index, out),
        Some(Value::String(text)) if !text.trim().is_empty() => {
            let id = format!("{index}:0");
            let text = clip(text.trim(), MAX_TRANSCRIPT_TEXT);
            out.push(if from_user {
                TranscriptItem::User { id, text }
            } else {
                TranscriptItem::Assistant { id, text }
            });
        }
        _ => {}
    }
}
