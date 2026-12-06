//! Turns agent status changes into notifications.
//!
//! A status in `[push] notify` (blocked, error, done) is notified once it has lasted the debounce
//! time, so agents flickering between states do not buzz the phone. When a notified agent moves
//! on (answered, looked at, closed), a `clear` notice with the same Web Push topic follows: it
//! dismisses the notification, or replaces it at the push service if it was not delivered yet.
//!
//! Agents the bridge finds when it (re)connects to herdr are not news: whatever state they are
//! in was reached before, and was notified then, if at all. Only what changes afterwards is.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use crate::backend::Backend;
use kelpie_proto::{Agent, AgentStatus, Event, PushNotice};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Push, send::Urgency, webpush};
use crate::state::Store;

/// Lines of a blocked agent's screen sent along.
const EXCERPT_LINES: usize = 12;
/// Largest excerpt, in bytes (the whole message must stay under 3993).
const MAX_EXCERPT: usize = 1500;

/// A status and when it began: what one notification is about.
type Seen = (AgentStatus, u64);

fn seen(agent: &Agent) -> Seen {
    (agent.status, agent.status_since_ms)
}

/// Watches the bridge's agents until `shutdown`.
pub(crate) async fn run(
    store: Arc<Store>,
    herdr: Backend,
    push: Arc<Push>,
    shutdown: CancellationToken,
) {
    let mut watcher = Watcher {
        store: store.clone(),
        herdr,
        push,
        notified: Arc::default(),
        scheduled: HashMap::new(),
        known: HashSet::new(),
    };
    loop {
        let mut events = store.subscribe(None);
        // Catch up after a resync (and pick up whatever is there at start): agents not seen
        // before are taken as they are.
        for agent in store.agents().agents {
            watcher.on_agent(agent, true);
        }
        // Until herdr's snapshot is in, new agents are what was there already.
        let mut connected = store.herdr().connected;
        loop {
            let item = tokio::select! {
                () = shutdown.cancelled() => return,
                item = events.next() => item,
            };
            match item.map(|i| i.event) {
                Some(Event::Agent(agent)) => watcher.on_agent(agent, !connected),
                Some(Event::AgentRemoved(removed)) => watcher.on_removed(&removed.pane_id),
                Some(Event::Herdr(status)) => connected = status.connected,
                Some(Event::Resync) | None => break,
            }
        }
    }
}

struct Watcher {
    store: Arc<Store>,
    herdr: Backend,
    push: Arc<Push>,
    /// What each pane's last notification was about.
    notified: Arc<Mutex<HashMap<String, Seen>>>,
    /// The last state a notification was scheduled for (or that was found as it is), per pane.
    scheduled: HashMap<String, Seen>,
    /// Panes seen since the bridge started.
    known: HashSet<String>,
}

impl Watcher {
    /// `found`: the agent is part of what herdr had when the bridge (re)connected, so a pane
    /// not seen before is taken as it is instead of notified.
    fn on_agent(&mut self, agent: Agent, found: bool) {
        let now = seen(&agent);
        if self.known.insert(agent.pane_id.clone()) && found {
            self.scheduled.insert(agent.pane_id, now);
            return;
        }
        if self.scheduled.get(&agent.pane_id) == Some(&now) {
            return;
        }
        {
            let mut notified = self.notified.lock().expect("notified lock");
            match notified.get(&agent.pane_id) {
                Some(previous) if *previous == now => return,
                Some(_) => {
                    notified.remove(&agent.pane_id);
                    self.clear(&agent.pane_id);
                }
                None => {}
            }
        }
        if self.push.policy().notifies(agent.status) {
            self.scheduled.insert(agent.pane_id.clone(), now);
            tokio::spawn(notify_later(
                self.store.clone(),
                self.herdr.clone(),
                self.push.clone(),
                self.notified.clone(),
                agent.pane_id,
                now,
            ));
        } else {
            self.scheduled.remove(&agent.pane_id);
        }
    }

    fn on_removed(&mut self, pane_id: &str) {
        self.known.remove(pane_id);
        self.scheduled.remove(pane_id);
        if self
            .notified
            .lock()
            .expect("notified lock")
            .remove(pane_id)
            .is_some()
        {
            self.clear(pane_id);
        }
    }

    fn clear(&self, pane_id: &str) {
        let push = self.push.clone();
        let notice = PushNotice::Clear {
            host_id: push.host_id().to_owned(),
            pane_id: pane_id.to_owned(),
        };
        let topic = topic(pane_id);
        tokio::spawn(async move { push.broadcast(&notice, Urgency::Normal, Some(&topic)).await });
    }
}

/// Notifies about `pane_id` being in state `expected` once the debounce time has passed, unless
/// it changed meanwhile.
async fn notify_later(
    store: Arc<Store>,
    herdr: Backend,
    push: Arc<Push>,
    notified: Arc<Mutex<HashMap<String, Seen>>>,
    pane_id: String,
    expected: Seen,
) {
    tokio::time::sleep(push.policy().debounce).await;
    if store.agent(&pane_id).is_none_or(|a| seen(&a) != expected) {
        return;
    }
    let excerpt = if expected.0 == AgentStatus::Blocked && push.policy().excerpt {
        match herdr.read(&pane_id, None).await {
            Ok(read) => excerpt(&read.text),
            Err(error) => {
                tracing::debug!(pane = %pane_id, %error, "no screen excerpt for the notification");
                None
            }
        }
    } else {
        None
    };
    // Check again and record under the lock the watcher takes, so a change arriving now either
    // stops this notification or is followed by a clear.
    let agent = {
        let mut notified = notified.lock().expect("notified lock");
        let Some(agent) = store.agent(&pane_id).filter(|a| seen(a) == expected) else {
            return;
        };
        notified.insert(pane_id.clone(), expected);
        agent
    };
    let urgency = match agent.status {
        AgentStatus::Blocked | AgentStatus::Error => Urgency::High,
        _ => Urgency::Normal,
    };
    let notice = notice(push.host_id(), push.host_label(), agent, excerpt);
    tracing::info!(pane = %pane_id, status = ?expected.0, "sending notification");
    push.broadcast(&notice, urgency, Some(&topic(&pane_id)))
        .await;
}

/// The notice for `agent`, without the excerpt if it would not fit one push message.
fn notice(host_id: &str, host_label: &str, agent: Agent, excerpt: Option<String>) -> PushNotice {
    let mut notice = PushNotice::Agent {
        host_id: host_id.to_owned(),
        host_label: host_label.to_owned(),
        agent: Box::new(agent),
        excerpt,
    };
    let fits =
        |n: &PushNotice| serde_json::to_vec(n).is_ok_and(|b| b.len() <= webpush::MAX_PLAINTEXT);
    if !fits(&notice)
        && let PushNotice::Agent { excerpt, .. } = &mut notice
    {
        *excerpt = None;
    }
    notice
}

/// The last non-blank lines of a screen, at most [`MAX_EXCERPT`] bytes (keeping the end).
fn excerpt(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let text = lines[lines.len().saturating_sub(EXCERPT_LINES)..].join("\n");
    let mut start = text.len().saturating_sub(MAX_EXCERPT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let text = &text[start..];
    (!text.is_empty()).then(|| text.to_owned())
}

/// The Web Push `Topic` for a pane's notices (at most 32 base64url characters): a newer notice
/// replaces an undelivered older one.
fn topic(pane_id: &str) -> String {
    let digest = Sha256::digest(pane_id.as_bytes());
    webpush::encode(&digest)[..22].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(status: AgentStatus) -> Agent {
        Agent {
            pane_id: "w1:p1".into(),
            terminal_id: "t1".into(),
            workspace_id: "w1".into(),
            workspace_name: "api".into(),
            tab_id: "w1:t1".into(),
            tab_name: "1".into(),
            pane_name: None,
            agent: Some("claude".into()),
            status,
            status_since_ms: 1,
        }
    }

    #[test]
    fn excerpts_keep_the_last_lines_and_bytes() {
        assert_eq!(excerpt("\n  \n"), None);
        let screen = (1..=30)
            .map(|i| format!("line {i}   "))
            .collect::<Vec<_>>()
            .join("\n\n");
        let text = excerpt(&screen).unwrap();
        assert!(text.starts_with("line 19\nline 20"), "{text}");
        assert!(text.ends_with("line 30"), "{text}");
        let wide = "é".repeat(2000);
        let text = excerpt(&wide).unwrap();
        assert!(text.len() <= MAX_EXCERPT && text.len() >= MAX_EXCERPT - 1);
    }

    #[test]
    fn oversized_excerpts_are_dropped() {
        let small = notice(
            "h",
            "box",
            agent(AgentStatus::Blocked),
            Some("Allow? (y/n)".into()),
        );
        assert!(matches!(
            small,
            PushNotice::Agent {
                excerpt: Some(_),
                ..
            }
        ));
        let huge = notice(
            "h",
            "box",
            agent(AgentStatus::Blocked),
            Some("\u{1}".repeat(1000)),
        );
        assert!(matches!(huge, PushNotice::Agent { excerpt: None, .. }));
    }

    #[test]
    fn topics_are_short_url_safe_and_per_pane() {
        let a = topic("w1:p1");
        assert_eq!(a.len(), 22);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(a, topic("w1:p1"));
        assert_ne!(a, topic("w1:p2"));
    }
}
