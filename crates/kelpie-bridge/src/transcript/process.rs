//! What an agent's process shows of the conversation it is in: the files it holds open, and when
//! it started (a conversation it writes to is newer). Used for agents whose session nothing
//! reports: every agent but Claude Code on herdr-core, and agents without herdr's integration.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

/// Clocks and timestamps rounded to seconds: a file this much older than the process may still
/// be its own.
const SLACK: Duration = Duration::from_secs(2);
/// Processes looked at below the agent's: wrappers (node, bun, a shell) start the real one.
const MAX_PROCESSES: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Process {
    /// When the agent started; `None` when that could not be found out.
    pub(crate) started: Option<SystemTime>,
    /// Files the agent, or a process it started, holds open.
    pub(crate) open: Vec<PathBuf>,
}

impl Process {
    /// Looks at the processes `pids` (the pane's foreground) and those they started.
    pub(crate) fn inspect(pids: &[u32]) -> Self {
        if pids.is_empty() {
            return Self::default();
        }
        Self {
            started: pids.iter().filter_map(|pid| started(*pid)).min(),
            open: open_files(&with_descendants(pids)),
        }
    }

    /// Whether something last changed at `time` can be this process's doing. When its start is
    /// unknown, anything can.
    pub(crate) fn since(&self, time: SystemTime) -> bool {
        self.started.is_none_or(|start| time + SLACK >= start)
    }

    /// [`Self::started`] in milliseconds since the epoch (0 when unknown).
    pub(crate) fn started_ms(&self) -> i64 {
        self.started
            .and_then(|start| start.checked_sub(SLACK))
            .and_then(|start| start.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            })
    }

    /// The open files inside `root`.
    pub(crate) fn open_inside<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a Path> {
        self.open
            .iter()
            .map(PathBuf::as_path)
            .filter(move |path| path.starts_with(root))
    }
}

fn program(name: &str, usual: &str) -> Command {
    // Services run with a short PATH; these live in the same place on every Unix.
    Command::new(if Path::new(usual).is_file() {
        usual
    } else {
        name
    })
}

fn output(command: &mut Command) -> Option<String> {
    let out = command.stderr(std::process::Stdio::null()).output().ok()?;
    // lsof fails when one of several processes is gone, and still lists the others.
    String::from_utf8(out.stdout).ok()
}

/// `pids` and the processes they started, and so on, up to [`MAX_PROCESSES`].
fn with_descendants(pids: &[u32]) -> Vec<u32> {
    let table =
        output(program("ps", "/bin/ps").args(["-A", "-o", "pid=,ppid="])).unwrap_or_default();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for line in table.lines() {
        let mut fields = line.split_whitespace().map(str::parse::<u32>);
        if let (Some(Ok(pid)), Some(Ok(parent))) = (fields.next(), fields.next()) {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut seen: HashSet<u32> = pids.iter().copied().collect();
    let mut all = pids.to_vec();
    let mut i = 0;
    while i < all.len() && all.len() < MAX_PROCESSES {
        for child in children.get(&all[i]).into_iter().flatten() {
            if seen.insert(*child) {
                all.push(*child);
            }
        }
        i += 1;
    }
    all.truncate(MAX_PROCESSES);
    all
}

/// When `pid` started, from its elapsed time (`ps -o etime`, the same on macOS and Linux).
fn started(pid: u32) -> Option<SystemTime> {
    let elapsed = output(program("ps", "/bin/ps").args(["-o", "etime=", "-p", &pid.to_string()]))?;
    SystemTime::now().checked_sub(parse_elapsed(elapsed.trim())?)
}

/// `[[dd-]hh:]mm:ss`.
fn parse_elapsed(text: &str) -> Option<Duration> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0;
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    for part in parts {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + seconds))
}

#[cfg(target_os = "linux")]
fn open_files(pids: &[u32]) -> Vec<PathBuf> {
    pids.iter()
        .filter_map(|pid| std::fs::read_dir(format!("/proc/{pid}/fd")).ok())
        .flat_map(|fds| fds.flatten())
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .filter(|path| path.is_absolute())
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn open_files(pids: &[u32]) -> Vec<PathBuf> {
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let out =
        output(program("lsof", "/usr/sbin/lsof").args(["-n", "-P", "-w", "-Fn", "-p", &list]))
            .unwrap_or_default();
    out.lines()
        .filter_map(|line| line.strip_prefix('n'))
        .filter(|name| name.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_times() {
        assert_eq!(parse_elapsed("00:07"), Some(Duration::from_secs(7)));
        assert_eq!(parse_elapsed("12:34"), Some(Duration::from_secs(754)));
        assert_eq!(parse_elapsed("01:00:00"), Some(Duration::from_secs(3600)));
        assert_eq!(
            parse_elapsed("05-23:22:09"),
            Some(Duration::from_secs(5 * 86_400 + 23 * 3600 + 22 * 60 + 9))
        );
        assert_eq!(parse_elapsed("7"), None);
        assert_eq!(parse_elapsed(""), None);
    }

    #[test]
    fn this_process_is_seen_with_its_open_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.jsonl");
        let _held = std::fs::File::create(&path).unwrap();
        let me = Process::inspect(&[std::process::id()]);
        let started = me.started.expect("start time");
        assert!(started <= SystemTime::now());
        assert!(me.since(SystemTime::now()));
        assert!(!me.since(started - Duration::from_secs(60)));
        let held = std::fs::canonicalize(&path).unwrap();
        assert!(
            me.open
                .iter()
                .any(|p| std::fs::canonicalize(p).ok() == Some(held.clone())),
            "{:?}",
            me.open
        );
        assert_eq!(Process::inspect(&[]), Process::default());
    }
}
