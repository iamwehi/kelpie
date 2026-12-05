//! Ordered, bounded log of [`Event`]s with resumable subscriptions.
//!
//! Event ids are `<epoch>-<seq>`. The epoch is random per bridge process, so ids from before a
//! restart are recognised as foreign. A client that resumes from an id still in the ring gets the
//! missed events; otherwise it gets `resync` (always the last event of a stream) and must refetch
//! `/v1/agents` and reconnect with that list's cursor.

use std::collections::VecDeque;

use kelpie_proto::Event;
use rand::RngExt;
use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sequenced {
    /// SSE id; `None` for `resync`.
    pub(crate) id: Option<String>,
    pub(crate) event: Event,
}

#[derive(Debug)]
pub(crate) struct EventLog {
    epoch: String,
    last_seq: u64,
    ring: VecDeque<(u64, Event)>,
    capacity: usize,
    tx: broadcast::Sender<(u64, Event)>,
}

impl EventLog {
    pub(crate) fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let epoch = format!("{:016x}", rand::rng().random::<u64>());
        let (tx, _) = broadcast::channel(capacity);
        Self {
            epoch,
            last_seq: 0,
            ring: VecDeque::with_capacity(capacity),
            capacity,
            tx,
        }
    }

    fn id(&self, seq: u64) -> String {
        format!("{}-{seq}", self.epoch)
    }

    /// Id of the last event appended (the position a fresh agent list corresponds to).
    pub(crate) fn cursor(&self) -> String {
        self.id(self.last_seq)
    }

    pub(crate) fn push(&mut self, event: Event) {
        self.last_seq += 1;
        if self.ring.len() == self.capacity {
            self.ring.pop_front();
        }
        self.ring.push_back((self.last_seq, event.clone()));
        let _ = self.tx.send((self.last_seq, event));
    }

    /// Subscribes after `last_event_id`, or from now if `None`.
    pub(crate) fn subscribe(&self, last_event_id: Option<&str>) -> Subscription {
        let live = self.tx.subscribe();
        let epoch = self.epoch.clone();
        let Some(last) = last_event_id else {
            return Subscription {
                epoch,
                replay: VecDeque::new(),
                live,
                state: State::Live,
            };
        };
        match self.replay_after(last) {
            Some(replay) => Subscription {
                epoch,
                replay,
                live,
                state: State::Live,
            },
            None => Subscription {
                epoch,
                replay: VecDeque::new(),
                live,
                state: State::ResyncPending,
            },
        }
    }

    fn replay_after(&self, last_event_id: &str) -> Option<VecDeque<Sequenced>> {
        let (epoch, seq) = last_event_id.rsplit_once('-')?;
        let seq: u64 = seq.parse().ok()?;
        if epoch != self.epoch || seq > self.last_seq {
            return None;
        }
        let oldest = self.ring.front().map_or(self.last_seq + 1, |(s, _)| *s);
        if seq + 1 < oldest {
            return None; // the events right after `seq` have been dropped
        }
        Some(
            self.ring
                .iter()
                .filter(|(s, _)| *s > seq)
                .map(|(s, e)| Sequenced {
                    id: Some(self.id(*s)),
                    event: e.clone(),
                })
                .collect(),
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Live,
    ResyncPending,
    Finished,
}

#[derive(Debug)]
pub(crate) struct Subscription {
    epoch: String,
    replay: VecDeque<Sequenced>,
    live: broadcast::Receiver<(u64, Event)>,
    state: State,
}

impl Subscription {
    fn sequenced(&self, seq: u64, event: Event) -> Sequenced {
        Sequenced {
            id: Some(format!("{}-{seq}", self.epoch)),
            event,
        }
    }

    fn resync(&mut self) -> Option<Sequenced> {
        self.state = State::Finished;
        Some(Sequenced {
            id: None,
            event: Event::Resync,
        })
    }

    /// Next event; `None` when the stream is over (after `resync`, or bridge shutdown).
    pub(crate) async fn next(&mut self) -> Option<Sequenced> {
        match self.state {
            State::Finished => return None,
            State::ResyncPending => return self.resync(),
            State::Live => {}
        }
        if let Some(e) = self.replay.pop_front() {
            return Some(e);
        }
        match self.live.recv().await {
            Ok((seq, event)) => Some(self.sequenced(seq, event)),
            Err(broadcast::error::RecvError::Lagged(_)) => self.resync(),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }

    /// Events available without waiting (tests).
    #[cfg(test)]
    pub(crate) fn drain_ready(&mut self) -> Vec<Event> {
        let mut out: Vec<Event> = self.replay.drain(..).map(|s| s.event).collect();
        loop {
            match self.live.try_recv() {
                Ok((_, e)) => out.push(e),
                Err(broadcast::error::TryRecvError::Lagged(_)) => out.push(Event::Resync),
                Err(_) => return out,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kelpie_proto::AgentRemoved;

    use super::*;

    fn removed(n: u32) -> Event {
        Event::AgentRemoved(AgentRemoved {
            pane_id: format!("p{n}"),
        })
    }

    #[tokio::test]
    async fn resumes_from_cursor_in_ring() {
        let mut log = EventLog::new(8);
        log.push(removed(1));
        let cursor = log.cursor();
        log.push(removed(2));
        log.push(removed(3));
        let mut sub = log.subscribe(Some(&cursor));
        assert_eq!(sub.next().await.unwrap().event, removed(2));
        let third = sub.next().await.unwrap();
        assert_eq!(third.event, removed(3));
        assert_eq!(third.id, Some(log.cursor()));
        log.push(removed(4));
        assert_eq!(sub.next().await.unwrap().event, removed(4));
    }

    #[tokio::test]
    async fn gap_foreign_epoch_and_future_ids_resync() {
        let mut log = EventLog::new(2);
        let start = log.cursor();
        for n in 1..=3 {
            log.push(removed(n));
        }
        for id in [
            start.as_str(),
            "deadbeef-1",
            &format!("{}-99", log.epoch),
            "garbage",
        ] {
            let mut sub = log.subscribe(Some(id));
            assert_eq!(
                sub.next().await,
                Some(Sequenced {
                    id: None,
                    event: Event::Resync
                }),
                "{id}"
            );
            assert_eq!(sub.next().await, None, "resync ends the stream");
        }
    }

    #[tokio::test]
    async fn oldest_retained_cursor_still_resumes() {
        let mut log = EventLog::new(2);
        log.push(removed(1));
        let cursor = log.cursor();
        log.push(removed(2));
        log.push(removed(3));
        let mut sub = log.subscribe(Some(&cursor));
        assert_eq!(sub.next().await.unwrap().event, removed(2));
    }

    #[tokio::test]
    async fn lagging_live_subscriber_resyncs() {
        let mut log = EventLog::new(2);
        let mut sub = log.subscribe(None);
        for n in 1..=5 {
            log.push(removed(n));
        }
        assert_eq!(sub.next().await.unwrap().event, Event::Resync);
        assert_eq!(sub.next().await, None);
    }

    #[tokio::test]
    async fn subscribe_none_does_not_replay() {
        let mut log = EventLog::new(8);
        log.push(removed(1));
        log.push(removed(2));
        let mut sub = log.subscribe(None);
        log.push(removed(3));
        assert_eq!(sub.next().await.unwrap().event, removed(3));
    }

    #[tokio::test]
    async fn zero_capacity_keeps_one_event() {
        let mut log = EventLog::new(0);
        log.push(removed(1));
        let cursor = log.cursor();
        log.push(removed(2));
        let mut sub = log.subscribe(Some(&cursor));
        assert_eq!(sub.next().await.unwrap().event, removed(2));
    }

    #[test]
    fn fresh_cursor_is_epoch_dash_zero() {
        let cursor = EventLog::new(4).cursor();
        assert!(cursor.ends_with("-0"), "{cursor}");
        assert_eq!(cursor.chars().filter(|c| *c == '-').count(), 1, "{cursor}");
    }
}
