//! The plain shells started from the app on herdr, which gives no way to mark a pane: the bridge
//! keeps their terminal ids (never reused, unlike pane ids) in a file, so they are still listed
//! after a restart. On herdr-core a label on the terminal does this instead.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub(crate) struct ShellMarks {
    /// Terminals of shells, and whether each was seen (marks read from the file are not, until
    /// herdr shows their terminal).
    terminals: HashMap<String, bool>,
    /// Panes of shells just started, until the bridge sees their terminal.
    pending: HashSet<String>,
    file: Option<PathBuf>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    terminals: Vec<String>,
}

impl ShellMarks {
    /// Marks kept in `file`, read from it now (none when it is missing or unreadable).
    pub(crate) fn in_file(file: PathBuf) -> Self {
        let terminals = match std::fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice::<Saved>(&bytes) {
                Ok(saved) => saved.terminals,
                Err(error) => {
                    tracing::warn!(%error, file = %file.display(), "ignoring unreadable shell list");
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self {
            terminals: terminals.into_iter().map(|t| (t, false)).collect(),
            pending: HashSet::new(),
            file: Some(file),
        }
    }

    /// Marks the shell just started in `pane_id`.
    pub(crate) fn mark(&mut self, pane_id: &str) {
        self.pending.insert(pane_id.to_owned());
    }

    /// Whether the pane `pane_id`, of terminal `terminal_id`, holds a shell started from the app.
    pub(crate) fn contains(&self, pane_id: &str, terminal_id: &str) -> bool {
        self.pending.contains(pane_id) || self.terminals.contains_key(terminal_id)
    }

    /// Follows the panes there are now (pane id → terminal id): a new shell's mark moves to its
    /// terminal, and the mark of a shell seen before and gone now goes.
    pub(crate) fn update<'a>(&mut self, panes: impl Iterator<Item = (&'a str, &'a str)>) {
        let before = self.saved();
        let present: HashSet<&str> = panes
            .map(|(pane, terminal)| {
                if self.pending.remove(pane) {
                    self.terminals.insert(terminal.to_owned(), true);
                }
                terminal
            })
            .collect();
        self.terminals.retain(|terminal, seen| {
            let here = present.contains(terminal.as_str());
            *seen |= here;
            here || !*seen
        });
        self.save_if_changed(before);
    }

    /// After a full snapshot of herdr: shells whose terminal is not in it are gone (herdr was
    /// restarted, or they ended while the bridge was away).
    pub(crate) fn snapshot<'a>(&mut self, panes: impl Iterator<Item = (&'a str, &'a str)>) {
        let panes: Vec<(&str, &str)> = panes.collect();
        self.update(panes.iter().copied());
        let before = self.saved();
        let present: HashSet<&str> = panes.iter().map(|(_, terminal)| *terminal).collect();
        self.terminals.retain(|t, _| present.contains(t.as_str()));
        self.save_if_changed(before);
    }

    fn saved(&self) -> Vec<String> {
        let mut terminals: Vec<String> = self.terminals.keys().cloned().collect();
        terminals.sort();
        terminals
    }

    fn save_if_changed(&self, before: Vec<String>) {
        let Some(file) = &self.file else { return };
        let terminals = self.saved();
        if terminals != before
            && let Err(error) = write(file, &Saved { terminals })
        {
            tracing::warn!(%error, file = %file.display(), "could not save the shell list");
        }
    }
}

fn write(file: &Path, saved: &Saved) -> std::io::Result<()> {
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec(saved)?)?;
    std::fs::rename(&temporary, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_follow_terminals_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shells.json");
        let mut marks = ShellMarks::in_file(file.clone());
        marks.mark("w2:p1");
        // Not seen yet: kept.
        marks.update([("w1:p1", "term_a")].into_iter());
        assert!(marks.contains("w2:p1", "term_?"));
        marks.update([("w1:p1", "term_a"), ("w2:p1", "term_b")].into_iter());
        assert!(marks.contains("w9:p9", "term_b"));
        assert!(!marks.contains("w1:p1", "term_a"));

        // A restarted bridge reads it back, and keeps it until herdr's snapshot says otherwise.
        let mut again = ShellMarks::in_file(file.clone());
        assert!(again.contains("w3:p1", "term_b"));
        again.update(std::iter::empty());
        assert!(again.contains("w3:p1", "term_b"));
        again.snapshot([("w3:p1", "term_b")].into_iter());
        assert!(again.contains("w3:p1", "term_b"));

        // Its pane goes: so does the mark, in the file too.
        again.update(std::iter::empty());
        assert!(!again.contains("w3:p1", "term_b"));
        assert!(!ShellMarks::in_file(file.clone()).contains("w3:p1", "term_b"));

        // Gone while the bridge was away: dropped at the first snapshot.
        let mut marks = ShellMarks::in_file(file.clone());
        marks.mark("w4:p1");
        marks.update([("w4:p1", "term_c")].into_iter());
        let mut restarted = ShellMarks::in_file(file);
        restarted.snapshot([("w1:p1", "term_a")].into_iter());
        assert!(!restarted.contains("w4:p1", "term_c"));
    }
}
