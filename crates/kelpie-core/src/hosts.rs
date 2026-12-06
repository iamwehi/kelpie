//! Several bridges at once: one connection loop per host, each with its own state, merged into a
//! single agent list (the app's inbox).
//!
//! Hosts are connected only between [`HostManager::start`] and [`HostManager::stop`] (the app
//! calls these when it comes to the foreground and leaves it). Every change is reported through a
//! [`Listener`].

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use kelpie_proto::{
    Agent, Event, NewSession, PaneInput, PaneOutput, PushSubscription, SessionOptions,
    SessionStarted, Transcript, Uploaded,
};
use tokio::task::JoinHandle;

use crate::{
    BridgeClient, ClientError,
    ssh::{ClientKey, SshConnector, SshError, SshTarget},
    transport::{Connector, UnixConnector},
    upload,
};

/// How to reach a bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// Over SSH (the app's only transport).
    Ssh(SshTarget),
    /// A bridge socket on this machine (desktop clients and tests).
    Local(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    /// Bridge id from pairing; a bridge answering with another id is refused.
    pub id: String,
    /// Name to show.
    pub label: String,
    /// Route to the bridge.
    pub transport: Transport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostStatus {
    /// Not connecting (the manager is stopped).
    Disconnected,
    Connecting,
    /// Connected and receiving events.
    Connected,
    /// The host refused this device's key: it has not been authorized yet (or was revoked).
    /// Retries continue, so the host connects as soon as the key is authorized.
    Unauthorized,
    /// The last attempt failed; a retry is scheduled.
    Error(String),
}

/// What the app shows about one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostState {
    pub id: String,
    pub label: String,
    pub status: HostStatus,
    /// The bridge's connection to herdr, as last reported.
    pub herdr_connected: bool,
    /// What the bridge gets agents from (`herdr`, `herdr-core`), as last reported; `None` from
    /// older bridges, which only know herdr.
    pub herdr_server: Option<String>,
    /// Whether every SSH hop uses post-quantum key exchange; `None` until connected over SSH.
    pub post_quantum: Option<bool>,
    /// The bridge lets the app start agents (capability `sessions`), as last reported.
    pub sessions: bool,
    /// The bridge lets the app close agents (capability `close`), as last reported.
    pub close: bool,
    /// The bridge serves agents' conversations as text (capability `transcripts`), as last
    /// reported.
    pub transcripts: bool,
    /// The bridge serves panes' live terminals (capability `terminal`), as last reported.
    pub terminal: bool,
    /// Largest file the bridge accepts (`None`: no uploads), as last reported.
    pub max_upload_bytes: Option<u64>,
    /// The bridge's VAPID key to register for push with; `None` when it sends no
    /// notifications (or is not connected yet).
    pub push_key: Option<String>,
    /// Whether this device's notifications reach the host.
    pub push: PushState,
}

/// This device's push registration with one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushState {
    /// The host sends no notifications, or has not been reached yet.
    Unavailable,
    /// The host could notify, but has no endpoint from this device yet.
    Unregistered,
    /// The host has this device's endpoint.
    Registered,
    /// Giving the host the endpoint failed.
    Failed(String),
}

/// One agent in the merged list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAgent {
    pub host_id: String,
    pub host_label: String,
    /// The agent as the bridge reports it.
    pub agent: Agent,
}

/// Receives state changes. Called from the manager's threads; implementations must not block.
pub trait Listener: Send + Sync {
    /// The state of every host, in id order.
    fn hosts_changed(&self, hosts: Vec<HostState>);
    /// Every agent of every host: most urgent status first, then longest in that status.
    fn agents_changed(&self, agents: Vec<HostAgent>);
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// No host with this id.
    #[error("unknown host {0}")]
    UnknownHost(String),
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Upload(#[from] upload::UploadError),
}

struct Host {
    config: HostConfig,
    client: BridgeClient,
    ssh: Option<Arc<SshConnector>>,
    state: HostState,
    agents: BTreeMap<String, Agent>,
    task: Option<JoinHandle<()>>,
    /// Where this device wants the host's notifications; sent on every connection.
    push: Option<PushSubscription>,
}

struct Inner {
    key: ClientKey,
    device_id: String,
    listener: Arc<dyn Listener>,
    hosts: Mutex<BTreeMap<String, Host>>,
    running: Mutex<bool>,
}

pub struct HostManager {
    inner: Arc<Inner>,
    runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for HostManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostManager")
            .field("device_id", &self.inner.device_id)
            .finish_non_exhaustive()
    }
}

impl HostManager {
    /// A manager that authenticates with `key`, identifies as `device_id` and runs its connection
    /// loops on `runtime`.
    pub fn new(
        key: ClientKey,
        device_id: impl Into<String>,
        listener: Arc<dyn Listener>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                key,
                device_id: device_id.into(),
                listener,
                hosts: Mutex::new(BTreeMap::new()),
                running: Mutex::new(false),
            }),
            runtime,
        }
    }

    /// Replaces the set of hosts. Unchanged hosts keep their connections; removed hosts are
    /// disconnected.
    pub fn set_hosts(&self, configs: Vec<HostConfig>) -> Result<(), SshError> {
        let ids: BTreeSet<String> = configs.iter().map(|c| c.id.clone()).collect();
        let changed: Vec<HostConfig> = {
            let hosts = self.inner.hosts.lock().expect("hosts lock");
            configs
                .into_iter()
                .filter(|c| hosts.get(&c.id).is_none_or(|h| h.config != *c))
                .collect()
        };
        let built = changed
            .into_iter()
            .map(|c| self.build(c))
            .collect::<Result<Vec<_>, _>>()?;
        {
            let mut hosts = self.inner.hosts.lock().expect("hosts lock");
            let removed: Vec<String> = hosts
                .keys()
                .filter(|id| !ids.contains(*id))
                .cloned()
                .collect();
            for id in removed {
                if let Some(host) = hosts.remove(&id) {
                    abort(host);
                }
            }
            for mut host in built {
                if let Some(old) = hosts.remove(&host.config.id) {
                    host.push = old.push.clone();
                    abort(old);
                }
                hosts.insert(host.config.id.clone(), host);
            }
        }
        if *self.inner.running.lock().expect("running lock") {
            self.spawn_missing();
        }
        self.notify();
        Ok(())
    }

    fn build(&self, config: HostConfig) -> Result<Host, SshError> {
        let (connector, ssh): (Arc<dyn Connector>, _) = match &config.transport {
            Transport::Ssh(target) => {
                let ssh = Arc::new(SshConnector::new(target.clone(), self.inner.key.clone())?);
                (ssh.clone(), Some(ssh))
            }
            Transport::Local(path) => (Arc::new(UnixConnector::new(path.clone())), None),
        };
        Ok(Host {
            client: BridgeClient::new(connector, self.inner.device_id.clone()),
            ssh,
            state: HostState {
                id: config.id.clone(),
                label: config.label.clone(),
                status: HostStatus::Disconnected,
                herdr_connected: false,
                herdr_server: None,
                post_quantum: None,
                sessions: false,
                close: false,
                transcripts: false,
                terminal: false,
                max_upload_bytes: None,
                push_key: None,
                push: PushState::Unavailable,
            },
            agents: BTreeMap::new(),
            task: None,
            push: None,
            config,
        })
    }

    pub fn start(&self) {
        *self.inner.running.lock().expect("running lock") = true;
        self.spawn_missing();
    }

    /// Stops every connection. Agents stay listed with their last known status.
    pub fn stop(&self) {
        *self.inner.running.lock().expect("running lock") = false;
        {
            let mut hosts = self.inner.hosts.lock().expect("hosts lock");
            for host in hosts.values_mut() {
                if let Some(task) = host.task.take() {
                    task.abort();
                }
                host.state.status = HostStatus::Disconnected;
            }
        }
        self.notify();
    }

    /// Reconnects every host now, skipping any pending retry delay.
    pub fn refresh(&self) {
        {
            let mut hosts = self.inner.hosts.lock().expect("hosts lock");
            for host in hosts.values_mut() {
                if let Some(task) = host.task.take() {
                    task.abort();
                }
            }
        }
        if *self.inner.running.lock().expect("running lock") {
            self.spawn_missing();
        }
    }

    fn spawn_missing(&self) {
        let mut hosts = self.inner.hosts.lock().expect("hosts lock");
        for (id, host) in hosts.iter_mut() {
            if host.task.is_none() {
                let inner = self.inner.clone();
                host.task = Some(self.runtime.spawn(host_loop(inner, id.clone())));
            }
        }
    }

    fn client(&self, host_id: &str) -> Result<BridgeClient, HostError> {
        self.inner
            .hosts
            .lock()
            .expect("hosts lock")
            .get(host_id)
            .map(|h| h.client.clone())
            .ok_or_else(|| HostError::UnknownHost(host_id.to_owned()))
    }

    /// Attaches to a pane's live terminal at `cols` × `rows` cells.
    pub async fn terminal(
        &self,
        host_id: &str,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<crate::terminal::TerminalStream, HostError> {
        Ok(self.client(host_id)?.terminal(pane_id, cols, rows).await?)
    }

    /// The visible screen of a pane, or `history_lines` of history.
    pub async fn output(
        &self,
        host_id: &str,
        pane_id: &str,
        history_lines: Option<u32>,
    ) -> Result<PaneOutput, HostError> {
        Ok(self.client(host_id)?.output(pane_id, history_lines).await?)
    }

    /// A pane's conversation after the cursor `after`, or its recent part.
    pub async fn transcript(
        &self,
        host_id: &str,
        pane_id: &str,
        after: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Transcript, HostError> {
        Ok(self
            .client(host_id)?
            .transcript(pane_id, after, branch)
            .await?)
    }

    /// Sends text and keys to a pane.
    pub async fn input(
        &self,
        host_id: &str,
        pane_id: &str,
        input: &PaneInput,
    ) -> Result<(), HostError> {
        Ok(self.client(host_id)?.input(pane_id, input).await?)
    }

    /// Closes the agent in a pane.
    pub async fn close(&self, host_id: &str, pane_id: &str) -> Result<(), HostError> {
        Ok(self.client(host_id)?.close(pane_id).await?)
    }

    /// Sends a file to the host in chunks; returns where it was saved. See [`upload::send`].
    pub async fn upload(
        &self,
        host_id: &str,
        name: &str,
        size: Option<u64>,
        source: Box<dyn upload::ChunkSource>,
        progress: impl Fn(u64) + Send,
    ) -> Result<Uploaded, HostError> {
        let client = self.client(host_id)?;
        Ok(upload::send(&client, name, size, source, progress).await?)
    }

    /// Sends `host_id`'s notifications to `subscription` (`None`: stop). Kept for the host's
    /// future connections; sent at once when it is connected.
    pub fn set_push(
        &self,
        host_id: &str,
        subscription: Option<PushSubscription>,
    ) -> Result<(), HostError> {
        let client = {
            let mut hosts = self.inner.hosts.lock().expect("hosts lock");
            let host = hosts
                .get_mut(host_id)
                .ok_or_else(|| HostError::UnknownHost(host_id.to_owned()))?;
            if host.push == subscription {
                return Ok(());
            }
            host.push.clone_from(&subscription);
            let live = host.state.status == HostStatus::Connected && host.state.push_key.is_some();
            live.then(|| host.client.clone())
        };
        let Some(client) = client else {
            return Ok(());
        };
        let inner = self.inner.clone();
        let host_id = host_id.to_owned();
        self.runtime.spawn(async move {
            let state = register_push(&client, subscription.as_ref()).await;
            update(&inner, &host_id, |h| {
                // Only if nothing newer was asked for meanwhile.
                if h.push == subscription {
                    h.state.push = state;
                }
            });
        });
        Ok(())
    }

    /// Asks the host to send this device a test notification now.
    pub async fn test_push(&self, host_id: &str) -> Result<(), HostError> {
        Ok(self.client(host_id)?.test_push().await?)
    }

    /// What the host offers for a new session.
    pub async fn session_options(&self, host_id: &str) -> Result<SessionOptions, HostError> {
        Ok(self.client(host_id)?.session_options().await?)
    }

    /// Starts an agent on a host.
    pub async fn start_session(
        &self,
        host_id: &str,
        session: &NewSession,
    ) -> Result<SessionStarted, HostError> {
        Ok(self.client(host_id)?.start_session(session).await?)
    }

    fn notify(&self) {
        notify(&self.inner);
    }
}

impl Drop for HostManager {
    fn drop(&mut self) {
        let mut hosts = self.inner.hosts.lock().expect("hosts lock");
        for (_, host) in std::mem::take(&mut *hosts) {
            abort(host);
        }
    }
}

fn abort(host: Host) {
    if let Some(task) = host.task {
        task.abort();
    }
}

fn notify(inner: &Inner) {
    let (states, mut agents) = {
        let hosts = inner.hosts.lock().expect("hosts lock");
        let states: Vec<HostState> = hosts.values().map(|h| h.state.clone()).collect();
        let agents: Vec<HostAgent> = hosts
            .values()
            .flat_map(|h| {
                h.agents.values().map(|a| HostAgent {
                    host_id: h.config.id.clone(),
                    host_label: h.config.label.clone(),
                    agent: a.clone(),
                })
            })
            .collect();
        (states, agents)
    };
    agents.sort_by(|a, b| {
        (
            a.agent.status.priority(),
            a.agent.status_since_ms,
            &a.host_label,
            &a.agent.pane_id,
        )
            .cmp(&(
                b.agent.status.priority(),
                b.agent.status_since_ms,
                &b.host_label,
                &b.agent.pane_id,
            ))
    });
    inner.listener.hosts_changed(states);
    inner.listener.agents_changed(agents);
}

fn update(inner: &Inner, host_id: &str, change: impl FnOnce(&mut Host)) {
    {
        let mut hosts = inner.hosts.lock().expect("hosts lock");
        let Some(host) = hosts.get_mut(host_id) else {
            return;
        };
        change(host);
    }
    notify(inner);
}

async fn host_loop(inner: Arc<Inner>, host_id: String) {
    let mut delay = MIN_RETRY;
    loop {
        update(&inner, &host_id, |h| {
            // A retry does not hide "connected" or "waiting for authorization".
            if !matches!(
                h.state.status,
                HostStatus::Connected | HostStatus::Unauthorized
            ) {
                h.state.status = HostStatus::Connecting;
            }
        });
        match host_session(&inner, &host_id).await {
            // The bridge asked for a resync or ended the stream: reconnect at once.
            Ok(()) => delay = MIN_RETRY,
            Err(error) => {
                tracing::info!(host = %host_id, %error, "host connection failed");
                update(&inner, &host_id, |h| {
                    h.state.status = status_after(&h.state.status, &error);
                });
                tokio::time::sleep(jitter(delay)).await;
                delay = (delay * 2).min(MAX_RETRY);
            }
        }
    }
}

const MIN_RETRY: Duration = Duration::from_millis(500);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// A random delay in `[delay/2, delay]`.
fn jitter(delay: Duration) -> Duration {
    let mut bytes = [0u8; 2];
    let fraction = match getrandom::fill(&mut bytes) {
        Ok(()) => f64::from(u16::from_le_bytes(bytes)) / f64::from(u16::MAX),
        Err(_) => 1.0,
    };
    delay.mul_f64(0.5 + fraction / 2.0)
}

#[derive(Debug, thiserror::Error)]
enum SessionError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error("a different bridge answers here (host id {found}); pair this machine again")]
    WrongBridge { found: String },
}

fn status_after(previous: &HostStatus, error: &SessionError) -> HostStatus {
    match error.ssh() {
        Some(SshError::AuthRejected { .. }) => HostStatus::Unauthorized,
        // While the key is not authorized yet, OpenSSH (PerSourcePenalties) starts dropping this
        // phone's connections before authentication; that is still "waiting for authorization".
        Some(SshError::Protocol { .. }) if *previous == HostStatus::Unauthorized => {
            HostStatus::Unauthorized
        }
        _ => HostStatus::Error(error.to_string()),
    }
}

impl SessionError {
    fn ssh(&self) -> Option<&SshError> {
        match self {
            Self::Ssh(e) => Some(e),
            Self::Client(ClientError::Connect(e)) => {
                e.get_ref().and_then(|e| e.downcast_ref::<SshError>())
            }
            _ => None,
        }
    }
}

/// Gives the host this device's endpoint (or takes it back).
async fn register_push(
    client: &BridgeClient,
    subscription: Option<&PushSubscription>,
) -> PushState {
    let result = match subscription {
        Some(subscription) => client.set_push(subscription).await,
        None => match client.remove_push().await {
            // Nothing registered: that is what was asked for.
            Err(ClientError::Status { status: 404, .. }) => Ok(()),
            other => other,
        },
    };
    match (result, subscription) {
        (Ok(()), Some(_)) => PushState::Registered,
        (Ok(()), None) => PushState::Unregistered,
        (Err(e), _) => {
            tracing::info!(error = %e, "push registration failed");
            PushState::Failed(match e {
                ClientError::Status {
                    problem:
                        Some(kelpie_proto::Problem {
                            detail: Some(detail),
                            ..
                        }),
                    ..
                } => detail,
                e => e.to_string(),
            })
        }
    }
}

async fn host_session(inner: &Inner, host_id: &str) -> Result<(), SessionError> {
    let (client, ssh, expected_id) = {
        let hosts = inner.hosts.lock().expect("hosts lock");
        let Some(host) = hosts.get(host_id) else {
            return Ok(());
        };
        (
            host.client.clone(),
            host.ssh.clone(),
            host.config.id.clone(),
        )
    };
    // The list first: its cursor must not be newer than the herdr state `info` reports, or a
    // herdr change between the two is in neither (it precedes the events we subscribe to).
    let list = client.agents().await?;
    let info = client.info().await?;
    if info.host_id != expected_id {
        return Err(SessionError::WrongBridge {
            found: info.host_id,
        });
    }
    let post_quantum = match &ssh {
        Some(ssh) => Some(ssh.security().await?.iter().all(|h| h.post_quantum())),
        None => None,
    };
    let push_key = info
        .push_key
        .filter(|_| info.capabilities.iter().any(|c| c == "push"));
    let subscription = {
        let hosts = inner.hosts.lock().expect("hosts lock");
        hosts.get(host_id).and_then(|h| h.push.clone())
    };
    let push = match (&push_key, &subscription) {
        (None, _) => PushState::Unavailable,
        (Some(_), None) => PushState::Unregistered,
        (Some(_), Some(subscription)) => register_push(&client, Some(subscription)).await,
    };
    let mut events = client.events(Some(&list.cursor)).await?;
    let mut stale_push = None;
    update(inner, host_id, |h| {
        h.state.status = HostStatus::Connected;
        h.state.herdr_connected = info.herdr.connected;
        h.state.herdr_server = info.herdr.server.clone();
        h.state.sessions = info.capabilities.iter().any(|c| c == "sessions");
        h.state.close = info.capabilities.iter().any(|c| c == "close");
        h.state.transcripts = info.capabilities.iter().any(|c| c == "transcripts");
        h.state.terminal = info.capabilities.iter().any(|c| c == "terminal");
        h.state.max_upload_bytes = info
            .max_upload_bytes
            .filter(|_| info.capabilities.iter().any(|c| c == "uploads"));
        h.state.post_quantum = post_quantum;
        h.state.push_key = push_key.clone();
        h.state.push = push;
        // Set while connecting, when `set_push` could not send it: send it now.
        if h.push != subscription && push_key.is_some() {
            stale_push = Some(h.push.clone());
        }
        h.agents = list
            .agents
            .into_iter()
            .map(|a| (a.pane_id.clone(), a))
            .collect();
    });
    if let Some(subscription) = stale_push {
        let state = register_push(&client, subscription.as_ref()).await;
        update(inner, host_id, |h| {
            if h.push == subscription {
                h.state.push = state;
            }
        });
    }
    while let Some(received) = events.next().await? {
        match received.event {
            Event::Agent(agent) => update(inner, host_id, |h| {
                h.agents.insert(agent.pane_id.clone(), agent);
            }),
            Event::AgentRemoved(removed) => update(inner, host_id, |h| {
                h.agents.remove(&removed.pane_id);
            }),
            Event::Herdr(herdr) => update(inner, host_id, |h| {
                h.state.herdr_connected = herdr.connected;
                if herdr.server.is_some() {
                    h.state.herdr_server = herdr.server;
                }
            }),
            Event::Resync => return Ok(()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(error: SshError) -> SessionError {
        SessionError::Client(ClientError::Connect(std::io::Error::other(error)))
    }

    #[test]
    fn dropped_connections_keep_waiting_for_authorization() {
        let hop = || "dev@box:22".to_owned();
        let rejected = ssh(SshError::AuthRejected { hop: hop() });
        let dropped = ssh(SshError::Protocol {
            hop: hop(),
            source: russh::Error::Disconnect,
        });
        assert_eq!(
            status_after(&HostStatus::Connecting, &rejected),
            HostStatus::Unauthorized
        );
        assert_eq!(
            status_after(&HostStatus::Unauthorized, &dropped),
            HostStatus::Unauthorized
        );
        assert!(matches!(
            status_after(&HostStatus::Connecting, &dropped),
            HostStatus::Error(_)
        ));
        let mismatch = ssh(SshError::HostKeyMismatch {
            hop: hop(),
            expected: "SHA256:a".into(),
            actual: "SHA256:b".into(),
        });
        assert!(matches!(
            status_after(&HostStatus::Unauthorized, &mismatch),
            HostStatus::Error(_)
        ));
    }

    #[test]
    fn jitter_stays_between_half_and_the_full_delay() {
        let delay = Duration::from_secs(1);
        for _ in 0..200 {
            let sample = jitter(delay);
            assert!(
                (delay / 2..=delay).contains(&sample),
                "{sample:?} outside {delay:?}"
            );
        }
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn status_after_wrong_bridge_rejected_keys_and_client_errors() {
        let wrong = SessionError::WrongBridge {
            found: "other-host".into(),
        };
        let expected =
            "a different bridge answers here (host id other-host); pair this machine again";
        for previous in [
            HostStatus::Disconnected,
            HostStatus::Connecting,
            HostStatus::Connected,
            HostStatus::Unauthorized,
            HostStatus::Error("earlier".into()),
        ] {
            match status_after(&previous, &wrong) {
                HostStatus::Error(message) => assert_eq!(message, expected),
                other => panic!("{other:?}"),
            }
        }

        let rejected = SessionError::Ssh(SshError::AuthRejected {
            hop: "dev@box:22".into(),
        });
        for previous in [
            HostStatus::Connecting,
            HostStatus::Unauthorized,
            HostStatus::Error("earlier".into()),
        ] {
            assert_eq!(status_after(&previous, &rejected), HostStatus::Unauthorized);
        }

        let decode = SessionError::Client(ClientError::Decode(
            serde_json::from_str::<u8>("no").unwrap_err(),
        ));
        assert!(matches!(
            status_after(&HostStatus::Unauthorized, &decode),
            HostStatus::Error(_)
        ));
    }
}
