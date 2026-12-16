//! Keeps the [`Store`] in step with herdr (`docs/VERIFY.md`, Proposal A).
//!
//! One long-lived subscription carries lifecycle events; every pane that hosts an agent gets its
//! own `pane.agent_status_changed` subscription. A lost event or a broken stream triggers a full
//! resync: resubscribe, take `session.snapshot`, reconcile. If herdr is unreachable the loop
//! retries with jittered exponential backoff.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use kelpie_herdr::{
    CallError, Client, StreamError,
    generated::{request::Subscription, subscription_event::PaneAgentStatusChangedEvent},
    version::{self, Compatibility},
    wire::Event,
};
use kelpie_proto::{HerdrStatus, SERVER_HERDR};
use rand::RngExt;
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{backend::Backend, state::Store};

fn lifecycle_subscriptions() -> Vec<Subscription> {
    use Subscription as S;
    vec![
        S::WorkspaceCreated,
        S::WorkspaceUpdated,
        S::WorkspaceRenamed,
        S::WorkspaceMoved,
        S::WorkspaceReordered,
        S::WorkspaceClosed,
        S::TabCreated,
        S::TabRenamed,
        S::TabMoved,
        S::TabClosed,
        S::PaneCreated,
        S::PaneUpdated,
        S::PaneMoved,
        S::PaneClosed,
        S::PaneExited,
        S::PaneAgentDetected,
    ]
}

#[derive(Debug, thiserror::Error)]
enum SyncError {
    #[error(transparent)]
    Call(#[from] CallError),
    #[error(transparent)]
    Version(#[from] version::Unsupported),
    #[error("lifecycle stream ended: {0}")]
    Lifecycle(StreamError),
    #[error("status stream for {pane} ended: {source}")]
    Status { pane: String, source: StreamError },
}

impl SyncError {
    /// Lost events and dropped streams are recovered at once; other failures back off.
    fn resync_immediately(&self) -> bool {
        matches!(
            self,
            Self::Lifecycle(StreamError::EventsLost)
                | Self::Status {
                    source: StreamError::EventsLost,
                    ..
                }
        )
    }
}

#[derive(Debug)]
enum StatusMsg {
    /// The subscription is live; refresh the pane to close the gap before it started.
    Started(String),
    Event(PaneAgentStatusChangedEvent),
    Ended {
        pane: String,
        error: StreamError,
    },
    Failed {
        pane: String,
        error: CallError,
    },
}

/// Jittered exponential backoff.
#[derive(Debug)]
pub(crate) struct Backoff {
    current: Duration,
    min: Duration,
    max: Duration,
}

impl Backoff {
    pub(crate) fn new(min: Duration, max: Duration) -> Self {
        Self {
            current: min,
            min,
            max,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.current = self.min;
    }

    /// Next delay: uniformly random in [current/2, current], then doubles `current`.
    pub(crate) fn next_delay(&mut self) -> Duration {
        let ceiling = self.current;
        self.current = (self.current * 2).min(self.max);
        let ms = u64::try_from(ceiling.as_millis())
            .unwrap_or(u64::MAX)
            .max(2);
        Duration::from_millis(rand::rng().random_range(ms / 2..=ms))
    }
}

/// Keeps `store` in step with the backend until `shutdown` is cancelled. On herdr-core, the
/// status of nanocode is read from its sessions in `nanocode_home`.
pub(crate) async fn run(
    backend: Backend,
    store: Arc<Store>,
    nanocode_home: Option<PathBuf>,
    shutdown: CancellationToken,
) {
    match backend {
        Backend::Herdr(client) => run_herdr(client, store, shutdown).await,
        Backend::Core(client) => {
            crate::sync_core::run(client, store, nanocode_home, shutdown).await;
        }
    }
}

/// Runs until `shutdown` is cancelled.
async fn run_herdr(client: Client, store: Arc<Store>, shutdown: CancellationToken) {
    let mut backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(30));
    loop {
        let outcome = tokio::select! {
            () = shutdown.cancelled() => return,
            outcome = session(&client, &store) => outcome,
        };
        let Err(error) = outcome;
        if error.resync_immediately() {
            tracing::info!(%error, "resynchronising with herdr");
            backoff.reset();
            continue;
        }
        tracing::warn!(%error, "herdr connection lost");
        store.set_herdr(HerdrStatus {
            connected: false,
            version: None,
            error: Some(error.to_string()),
            server: Some(SERVER_HERDR.into()),
        });
        let delay = backoff.next_delay();
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// One connected session; only returns on failure.
async fn session(
    client: &Client,
    store: &Arc<Store>,
) -> Result<std::convert::Infallible, SyncError> {
    let pong = client.ping().await?;
    if let Compatibility::ProtocolDiffers { server } = version::check(&pong)? {
        tracing::warn!(
            server,
            expected = kelpie_herdr::generated::SCHEMA_PROTOCOL,
            "herdr protocol differs from the schema snapshot"
        );
    }

    // Subscribe before the snapshot so nothing between the two is missed.
    let mut lifecycle = client.subscribe(lifecycle_subscriptions()).await?;
    store.reconcile(client.snapshot().await?);
    store.set_herdr(HerdrStatus {
        connected: true,
        version: Some(pong.version),
        error: None,
        server: Some(SERVER_HERDR.into()),
    });

    let (tx, mut rx) = mpsc::channel(256);
    let mut watchers = Watchers::new(client.clone(), tx);
    watchers.sync(store);

    loop {
        tokio::select! {
            event = lifecycle.next() => match event {
                Ok(Event::Lifecycle(data)) => store.apply_lifecycle(*data),
                Ok(Event::AgentStatusChanged(e)) => store.apply_status(e),
                Ok(Event::Other { kind }) => tracing::debug!(kind, "ignoring herdr event"),
                Err(e) => return Err(SyncError::Lifecycle(e)),
            },
            Some(msg) = rx.recv() => match msg {
                StatusMsg::Started(pane) => match client.pane_get(&pane).await {
                    Ok(info) => store.refresh_pane(info),
                    Err(CallError::Herdr(e)) if e.code == "pane_not_found" => {}
                    Err(e) => return Err(e.into()),
                },
                StatusMsg::Event(e) => store.apply_status(e),
                // A pane closing ends its status stream; that is expected.
                StatusMsg::Ended { pane, .. } | StatusMsg::Failed { pane, .. } if !store.has_pane(&pane) => {
                    watchers.forget(&pane);
                }
                StatusMsg::Ended { pane, error } => return Err(SyncError::Status { pane, source: error }),
                StatusMsg::Failed { error, .. } => return Err(error.into()),
            },
        }
        watchers.sync(store);
    }
}

struct Watchers {
    client: Client,
    tx: mpsc::Sender<StatusMsg>,
    tasks: JoinSet<()>,
    by_pane: HashMap<String, tokio::task::AbortHandle>,
}

impl Watchers {
    fn new(client: Client, tx: mpsc::Sender<StatusMsg>) -> Self {
        Self {
            client,
            tx,
            tasks: JoinSet::new(),
            by_pane: HashMap::new(),
        }
    }

    fn sync(&mut self, store: &Store) {
        let wanted = store.watched_panes();
        self.by_pane.retain(|pane, handle| {
            let keep = wanted.contains(pane);
            if !keep {
                handle.abort();
            }
            keep
        });
        for pane in wanted {
            if self.by_pane.contains_key(&pane) {
                continue;
            }
            let handle =
                self.tasks
                    .spawn(watch(self.client.clone(), pane.clone(), self.tx.clone()));
            self.by_pane.insert(pane, handle);
        }
        while self.tasks.try_join_next().is_some() {}
    }

    fn forget(&mut self, pane: &str) {
        if let Some(handle) = self.by_pane.remove(pane) {
            handle.abort();
        }
    }
}

impl Drop for Watchers {
    fn drop(&mut self) {
        self.tasks.abort_all();
    }
}

async fn watch(client: Client, pane: String, tx: mpsc::Sender<StatusMsg>) {
    let subscription = Subscription::PaneAgentStatusChanged {
        pane_id: pane.clone(),
        agent_status: None,
    };
    let mut stream = match client.subscribe(vec![subscription]).await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = tx.send(StatusMsg::Failed { pane, error }).await;
            return;
        }
    };
    if tx.send(StatusMsg::Started(pane.clone())).await.is_err() {
        return;
    }
    loop {
        match stream.next().await {
            Ok(Event::AgentStatusChanged(e)) => {
                if tx.send(StatusMsg::Event(e)).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(error) => {
                let _ = tx.send(StatusMsg::Ended { pane, error }).await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_with_jitter_and_caps() {
        let mut b = Backoff::new(Duration::from_millis(100), Duration::from_millis(400));
        let d1 = b.next_delay();
        assert!((50..=100).contains(&d1.as_millis()), "{d1:?}");
        let d2 = b.next_delay();
        assert!((100..=200).contains(&d2.as_millis()), "{d2:?}");
        for _ in 0..5 {
            assert!(b.next_delay() <= Duration::from_millis(400));
        }
        b.reset();
        assert!(b.next_delay() <= Duration::from_millis(100));
    }
}
