//! The UniFFI surface used by the Android app. Thin wrappers over [`crate::hosts`], [`crate::ssh`]
//! and `kelpie_proto` with FFI-friendly records.

use std::sync::Arc;

use kelpie_proto::{
    Agent, AgentStatus, NewSession, PaneInput, Problem, PushNotice, PushSubscription,
    TranscriptItem, pairing::Pairing,
};

use crate::{
    ClientError,
    hosts::{
        self, HostAgent, HostConfig, HostManager, HostState, HostStatus, PushState, Transport,
    },
    ssh::{ClientKey, Hop, SshTarget},
    upload::{ChunkSource, UploadError},
};

/// Errors reported to Kotlin.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum KelpieError {
    /// Bad input (key, pairing code, host configuration).
    #[error("{0}")]
    Invalid(String),
    /// No host with this id.
    #[error("{0}")]
    UnknownHost(String),
    /// The request to the bridge failed.
    #[error("{0}")]
    Request(String),
    /// The bridge turned the request down (a 4xx answer: unknown pane, feature off, too many
    /// open); asking again will not help.
    #[error("{0}")]
    Refused(String),
}

impl From<hosts::HostError> for KelpieError {
    fn from(e: hosts::HostError) -> Self {
        match e {
            hosts::HostError::UnknownHost(_) => Self::UnknownHost(e.to_string()),
            hosts::HostError::Client(e) | hosts::HostError::Upload(UploadError::Client(e)) => {
                if matches!(
                    e,
                    ClientError::Status {
                        status: 400..=499,
                        ..
                    }
                ) {
                    Self::Refused(client_message(e))
                } else {
                    Self::Request(client_message(e))
                }
            }
            hosts::HostError::Upload(e) => Self::Request(e.to_string()),
        }
    }
}

/// The bridge's own explanation, which reads better than "bridge returned 422: ...".
fn client_message(e: ClientError) -> String {
    match e {
        ClientError::Status {
            problem:
                Some(Problem {
                    detail: Some(detail),
                    ..
                }),
            ..
        } => detail,
        e => e.to_string(),
    }
}

/// An exception thrown by app code UniFFI calls back into.
impl From<uniffi::UnexpectedUniFFICallbackError> for KelpieError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Request(e.reason)
    }
}

/// The device's SSH key.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DeviceKey {
    /// OpenSSH private key; store it encrypted.
    pub private_openssh: String,
    /// `authorized_keys` line to show the user.
    pub public_openssh: String,
    /// `SHA256:…`.
    pub fingerprint: String,
}

fn device_key(key: &ClientKey) -> DeviceKey {
    DeviceKey {
        private_openssh: key.to_openssh().to_string(),
        public_openssh: key.public_openssh(),
        fingerprint: key.fingerprint(),
    }
}

/// Makes a new Ed25519 device key.
#[uniffi::export]
pub fn generate_device_key(comment: String) -> Result<DeviceKey, KelpieError> {
    let key = ClientKey::generate(&comment).map_err(|e| KelpieError::Invalid(e.to_string()))?;
    Ok(device_key(&key))
}

/// Public half and fingerprint of a stored device key.
#[uniffi::export]
pub fn device_key_info(private_openssh: String) -> Result<DeviceKey, KelpieError> {
    let key = ClientKey::from_openssh(&private_openssh)
        .map_err(|e| KelpieError::Invalid(e.to_string()))?;
    Ok(device_key(&key))
}

/// One SSH server on the way to a bridge.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HopRecord {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Pinned `SHA256:…` host key fingerprint.
    pub host_key: String,
    /// Accept only post-quantum key exchange.
    pub require_pq: bool,
}

/// A paired host, as the app stores it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HostRecord {
    pub id: String,
    pub label: String,
    /// Jump hosts first, the bridge's machine last.
    pub hops: Vec<HopRecord>,
    /// Bridge socket path on the last hop.
    pub socket: String,
}

/// Reads a scanned or pasted pairing code into a host record.
#[uniffi::export]
pub fn parse_pairing(text: String) -> Result<HostRecord, KelpieError> {
    let pairing = Pairing::decode(&text).map_err(|e| KelpieError::Invalid(e.to_string()))?;
    let target = SshTarget::from_pairing(&pairing.ssh);
    Ok(HostRecord {
        id: pairing.host_id,
        label: pairing.label,
        hops: target
            .hops
            .into_iter()
            .map(|h| HopRecord {
                host: h.host,
                port: h.port,
                user: h.user,
                host_key: h.host_key,
                require_pq: h.require_pq,
            })
            .collect(),
        socket: target.socket,
    })
}

/// Whether herdr accepts `key` (e.g. `enter`, `ctrl+c`, `up`).
#[uniffi::export]
pub fn is_valid_key(key: String) -> bool {
    kelpie_proto::keys::is_valid_key(&key)
}

/// A QR code as a square of modules, row by row (`true` = dark), without quiet zone.
#[derive(Debug, Clone, uniffi::Record)]
pub struct QrMatrix {
    /// Modules per side.
    pub size: u32,
    /// `size * size` modules.
    pub modules: Vec<bool>,
}

/// Encodes `text` as a QR code (medium error correction).
#[uniffi::export]
pub fn qr_code(text: String) -> Result<QrMatrix, KelpieError> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| KelpieError::Invalid(e.to_string()))?;
    Ok(QrMatrix {
        size: u32::try_from(code.width()).expect("QR codes are small"),
        modules: code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConnectionStatus {
    /// Not connecting (app in the background).
    Disconnected,
    Connecting,
    Connected,
    /// The host does not accept this device's key yet; retrying.
    Unauthorized,
    /// The last attempt failed; retrying.
    Failed {
        message: String,
    },
}

/// What the app shows about a host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HostStateRecord {
    pub id: String,
    pub label: String,
    pub status: ConnectionStatus,
    /// The bridge reaches herdr.
    pub herdr_connected: bool,
    /// What the bridge gets agents from: `herdr` or `herdr-core`; `None` from older bridges
    /// (herdr).
    pub herdr_server: Option<String>,
    /// Every hop is post-quantum; unknown until connected.
    pub post_quantum: Option<bool>,
    /// The app may start agents on this host.
    pub sessions: bool,
    /// The app may close agents on this host.
    pub close: bool,
    /// The host can show conversations as text (for the agents it knows how to read).
    pub transcripts: bool,
    /// The host can show a pane's live terminal.
    pub terminal: bool,
    /// Largest file the app may send to this host; `None` when it takes no files.
    pub max_upload_bytes: Option<u64>,
    /// The host's VAPID key, to pass to `UnifiedPush.register`; `None` when it sends no
    /// notifications (or has not been reached yet).
    pub push_key: Option<String>,
    /// Whether this phone's notifications reach the host.
    pub push: PushStatus,
}

/// This phone's push registration with a host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PushStatus {
    /// The host sends no notifications, or has not been reached yet.
    Unavailable,
    /// The host could notify, but has no endpoint from this phone yet.
    Unregistered,
    /// The host has this phone's endpoint.
    Registered,
    /// Giving the host the endpoint failed.
    Failed { message: String },
}

impl From<PushState> for PushStatus {
    fn from(s: PushState) -> Self {
        match s {
            PushState::Unavailable => Self::Unavailable,
            PushState::Unregistered => Self::Unregistered,
            PushState::Registered => Self::Registered,
            PushState::Failed(message) => Self::Failed { message },
        }
    }
}

/// Where a host sends this phone's notifications: what the UnifiedPush distributor handed out.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushSubscriptionRecord {
    /// Endpoint URL.
    pub endpoint: String,
    /// The phone's P-256 public key, uncompressed, base64url.
    pub p256dh: String,
    /// The phone's auth secret, base64url.
    pub auth: String,
}

/// A notification from a host, decrypted.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PushNoticeRecord {
    /// An agent needs attention (`agent.status`: blocked, error or done).
    Agent {
        agent: AgentRecord,
        /// The last lines of its screen, for blocked agents.
        excerpt: Option<String>,
    },
    /// The agent needs no attention any more: dismiss its notification.
    Clear { host_id: String, pane_id: String },
    /// A test notification.
    Test { host_id: String, host_label: String },
}

/// Reads a decrypted push message; `None` for anything this version does not understand.
#[uniffi::export]
pub fn decode_push_notice(content: Vec<u8>) -> Option<PushNoticeRecord> {
    match serde_json::from_slice::<PushNotice>(&content).ok()? {
        PushNotice::Agent {
            host_id,
            host_label,
            agent,
            excerpt,
        } => Some(PushNoticeRecord::Agent {
            agent: agent_record(host_id, host_label, *agent),
            excerpt,
        }),
        PushNotice::Clear { host_id, pane_id } => {
            Some(PushNoticeRecord::Clear { host_id, pane_id })
        }
        PushNotice::Test {
            host_id,
            host_label,
        } => Some(PushNoticeRecord::Test {
            host_id,
            host_label,
        }),
        PushNotice::Unknown => None,
    }
}

fn agent_record(host_id: String, host_label: String, agent: Agent) -> AgentRecord {
    AgentRecord {
        host_id,
        host_label,
        pane_id: agent.pane_id,
        agent: agent.agent,
        status: agent.status.into(),
        status_since_ms: agent.status_since_ms,
        workspace: agent.workspace_name,
        workspace_id: agent.workspace_id,
        tab: agent.tab_name,
        pane_name: agent.pane_name,
    }
}

/// One entry of an agent's conversation.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum TranscriptItemRecord {
    /// Something the user wrote.
    User { id: String, text: String },
    /// The agent's answer (Markdown).
    Assistant { id: String, text: String },
    /// The agent used a tool; `tool_id` pairs it with its result.
    ToolCall {
        id: String,
        tool_id: String,
        name: String,
        /// One line saying what the call does; may be empty.
        summary: String,
        /// The whole input (JSON), possibly cut short.
        input: Option<String>,
    },
    /// What a tool answered, possibly cut short.
    ToolResult {
        id: String,
        tool_id: String,
        text: String,
        is_error: bool,
    },
}

/// Part of an agent's conversation.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TranscriptRecord {
    /// New items, oldest first.
    pub items: Vec<TranscriptItemRecord>,
    /// Pass to the next call to get only what follows.
    pub cursor: String,
    /// `items` replace what the app holds (first read, or the agent began another conversation).
    pub reset: bool,
    /// Older items were left out.
    pub truncated: bool,
    /// Forks in the conversation: added to what the app holds, or replacing it on `reset`.
    pub branches: Vec<TranscriptBranchRecord>,
    /// The branch shown is the one the agent is on.
    pub live: bool,
}

/// A point where the conversation continued in several ways.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TranscriptBranchRecord {
    /// The first shown item after the fork.
    pub item_id: String,
    /// Which of `leaves` is shown.
    pub index: u32,
    /// One per branch, oldest first: pass it as `branch` to read that branch.
    pub leaves: Vec<String>,
}

/// What a host offers for a new session.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SessionOptionsRecord {
    /// Agents that may be started (`claude`, `codex`, ...).
    pub agents: Vec<String>,
    /// Suggested directories, absolute, most relevant first.
    pub directories: Vec<String>,
    /// Home directory on the host.
    pub home: String,
    /// Workspaces a session can open a tab in.
    pub workspaces: Vec<WorkspaceRecord>,
    /// Agents that can be started with another model, each with models to suggest (most likely
    /// first; any name may be given).
    pub models: std::collections::HashMap<String, Vec<String>>,
    /// Agents that have profiles (Hermes), each with its profiles, the one used by default first.
    pub profiles: std::collections::HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceRecord {
    pub id: String,
    pub label: String,
}

/// A session to start: `agent` in `cwd`, in a new workspace or a new tab of `workspace_id`.
/// `prompt` is sent once the agent is ready. `model` (for one of
/// [`SessionOptionsRecord::models`]' agents) and `profile` (one of
/// [`SessionOptionsRecord::profiles`]) start it with other than its defaults.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NewSessionRecord {
    pub agent: String,
    pub cwd: String,
    pub workspace_id: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SessionStartedRecord {
    pub pane_id: String,
    /// Ready for input; when false it is starting or asking a question, and the prompt was not
    /// sent.
    pub ready: bool,
    /// The first prompt was sent.
    pub prompted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentState {
    /// Needs input.
    Blocked,
    /// Exited while working.
    Error,
    Done,
    Working,
    Idle,
    Unknown,
}

impl From<AgentStatus> for AgentState {
    fn from(s: AgentStatus) -> Self {
        match s {
            AgentStatus::Blocked => Self::Blocked,
            AgentStatus::Error => Self::Error,
            AgentStatus::Done => Self::Done,
            AgentStatus::Working => Self::Working,
            AgentStatus::Idle => Self::Idle,
            AgentStatus::Unknown => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentRecord {
    pub host_id: String,
    pub host_label: String,
    /// herdr pane id.
    pub pane_id: String,
    /// Agent kind (`claude`, `codex`, …).
    pub agent: Option<String>,
    pub status: AgentState,
    /// When the status began (ms since the Unix epoch).
    pub status_since_ms: u64,
    /// herdr workspace name.
    pub workspace: String,
    /// herdr workspace id: names can repeat, ids do not (on one host).
    pub workspace_id: String,
    /// herdr tab name.
    pub tab: String,
    /// Pane name, if set.
    pub pane_name: Option<String>,
}

/// Receives host and inbox updates (on a background thread).
#[uniffi::export(with_foreign)]
pub trait HostListener: Send + Sync {
    /// Every host's state.
    fn on_hosts(&self, hosts: Vec<HostStateRecord>);
    /// The inbox: most urgent first.
    fn on_agents(&self, agents: Vec<AgentRecord>);
}

struct ListenerAdapter(Arc<dyn HostListener>);

/// Supplies a file being uploaded and hears how far it got.
#[uniffi::export(with_foreign)]
pub trait UploadSource: Send + Sync {
    /// The next bytes, at most `max` (fewer only at the end); empty once everything was read.
    /// Called on a background thread; may block.
    fn read(&self, max: u32) -> Result<Vec<u8>, KelpieError>;
    /// Bytes the host has received so far.
    fn on_progress(&self, sent: u64);
}

struct SourceAdapter(Arc<dyn UploadSource>);

impl ChunkSource for SourceAdapter {
    fn read(&mut self, max: usize) -> std::io::Result<Vec<u8>> {
        self.0
            .read(u32::try_from(max).unwrap_or(u32::MAX))
            .map_err(std::io::Error::other)
    }
}

impl hosts::Listener for ListenerAdapter {
    fn hosts_changed(&self, hosts: Vec<HostState>) {
        self.0.on_hosts(
            hosts
                .into_iter()
                .map(|h| HostStateRecord {
                    id: h.id,
                    label: h.label,
                    status: match h.status {
                        HostStatus::Disconnected => ConnectionStatus::Disconnected,
                        HostStatus::Connecting => ConnectionStatus::Connecting,
                        HostStatus::Connected => ConnectionStatus::Connected,
                        HostStatus::Unauthorized => ConnectionStatus::Unauthorized,
                        HostStatus::Error(message) => ConnectionStatus::Failed { message },
                    },
                    herdr_connected: h.herdr_connected,
                    herdr_server: h.herdr_server,
                    post_quantum: h.post_quantum,
                    sessions: h.sessions,
                    close: h.close,
                    transcripts: h.transcripts,
                    terminal: h.terminal,
                    max_upload_bytes: h.max_upload_bytes,
                    push_key: h.push_key,
                    push: h.push.into(),
                })
                .collect(),
        );
    }

    fn agents_changed(&self, agents: Vec<HostAgent>) {
        self.0.on_agents(
            agents
                .into_iter()
                .map(|a| agent_record(a.host_id, a.host_label, a.agent))
                .collect(),
        );
    }
}

/// All paired hosts: connections, inbox and pane actions.
#[derive(uniffi::Object)]
pub struct KelpieHosts {
    pub(crate) manager: Arc<HostManager>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl std::fmt::Debug for KelpieHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KelpieHosts")
            .field("manager", &self.manager)
            .finish_non_exhaustive()
    }
}

impl Drop for KelpieHosts {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl KelpieHosts {
    pub(crate) fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().expect("runtime lives until drop")
    }

    /// Runs `f` on the manager's runtime (network I/O needs tokio) and awaits it from the
    /// caller's executor.
    pub(crate) async fn on_runtime<T: Send + 'static>(
        &self,
        f: impl Future<Output = Result<T, KelpieError>> + Send + 'static,
    ) -> Result<T, KelpieError> {
        self.runtime()
            .spawn(f)
            .await
            .map_err(|e| KelpieError::Request(e.to_string()))?
    }
}

#[uniffi::export]
impl KelpieHosts {
    /// Hosts authenticating with `device_key` (OpenSSH private key) as `device_id`.
    #[uniffi::constructor]
    pub fn new(
        device_key: String,
        device_id: String,
        listener: Arc<dyn HostListener>,
    ) -> Result<Arc<Self>, KelpieError> {
        let key = ClientKey::from_openssh(&device_key)
            .map_err(|e| KelpieError::Invalid(e.to_string()))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("kelpie-core")
            .enable_all()
            .build()
            .map_err(|e| KelpieError::Invalid(e.to_string()))?;
        let manager = HostManager::new(
            key,
            device_id,
            Arc::new(ListenerAdapter(listener)),
            runtime.handle().clone(),
        );
        Ok(Arc::new(Self {
            manager: Arc::new(manager),
            runtime: Some(runtime),
        }))
    }

    /// Replaces the set of hosts.
    pub fn set_hosts(&self, hosts: Vec<HostRecord>) -> Result<(), KelpieError> {
        let _guard = self.runtime().enter();
        let configs = hosts
            .into_iter()
            .map(|h| HostConfig {
                id: h.id,
                label: h.label,
                transport: Transport::Ssh(SshTarget {
                    hops: h
                        .hops
                        .into_iter()
                        .map(|hop| Hop {
                            host: hop.host,
                            port: hop.port,
                            user: hop.user,
                            host_key: hop.host_key,
                            require_pq: hop.require_pq,
                        })
                        .collect(),
                    socket: h.socket,
                }),
            })
            .collect();
        self.manager
            .set_hosts(configs)
            .map_err(|e| KelpieError::Invalid(e.to_string()))
    }

    /// Connects to every host (app in the foreground).
    pub fn start(&self) {
        self.manager.start();
    }

    /// Disconnects from every host (app in the background).
    pub fn stop(&self) {
        self.manager.stop();
    }

    /// Reconnects every host now (pull to refresh).
    pub fn refresh(&self) {
        self.manager.refresh();
    }

    /// The pane's visible screen, or `history_lines` of history, as plain text.
    pub async fn output(
        &self,
        host_id: String,
        pane_id: String,
        history_lines: Option<u32>,
    ) -> Result<String, KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move {
            Ok(manager
                .output(&host_id, &pane_id, history_lines)
                .await?
                .text)
        })
        .await
    }

    /// The conversation of the agent in a pane after the cursor `after` (or its recent part), of
    /// the branch continuing from `branch` when given, or
    /// `None` when the host has no transcript for it and only the terminal can be shown.
    pub async fn transcript(
        &self,
        host_id: String,
        pane_id: String,
        after: Option<String>,
        branch: Option<String>,
    ) -> Result<Option<TranscriptRecord>, KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move {
            let transcript = match manager
                .transcript(&host_id, &pane_id, after.as_deref(), branch.as_deref())
                .await
            {
                Ok(transcript) => transcript,
                Err(hosts::HostError::Client(ClientError::Status {
                    status: 403 | 404, ..
                })) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let items = transcript
                .items
                .into_iter()
                .filter_map(|item| match item {
                    TranscriptItem::User { id, text } => {
                        Some(TranscriptItemRecord::User { id, text })
                    }
                    TranscriptItem::Assistant { id, text } => {
                        Some(TranscriptItemRecord::Assistant { id, text })
                    }
                    TranscriptItem::ToolCall {
                        id,
                        tool_id,
                        name,
                        summary,
                        input,
                    } => Some(TranscriptItemRecord::ToolCall {
                        id,
                        tool_id,
                        name,
                        summary,
                        input,
                    }),
                    TranscriptItem::ToolResult {
                        id,
                        tool_id,
                        text,
                        is_error,
                    } => Some(TranscriptItemRecord::ToolResult {
                        id,
                        tool_id,
                        text,
                        is_error,
                    }),
                    TranscriptItem::Unknown => None,
                })
                .collect();
            Ok(Some(TranscriptRecord {
                items,
                cursor: transcript.cursor,
                reset: transcript.reset,
                truncated: transcript.truncated,
                branches: transcript
                    .branches
                    .into_iter()
                    .map(|b| TranscriptBranchRecord {
                        item_id: b.item_id,
                        index: b.index,
                        leaves: b.leaves,
                    })
                    .collect(),
                live: transcript.live,
            }))
        })
        .await
    }

    /// What `host_id` offers for a new session.
    pub async fn session_options(
        &self,
        host_id: String,
    ) -> Result<SessionOptionsRecord, KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move {
            let options = manager.session_options(&host_id).await?;
            Ok(SessionOptionsRecord {
                agents: options.agents,
                directories: options.directories,
                home: options.home,
                workspaces: options
                    .workspaces
                    .into_iter()
                    .map(|w| WorkspaceRecord {
                        id: w.workspace_id,
                        label: w.label,
                    })
                    .collect(),
                models: options.models.into_iter().collect(),
                profiles: options.profiles.into_iter().collect(),
            })
        })
        .await
    }

    /// Starts a session on `host_id` (see [`NewSessionRecord`]). Takes as long as the agent needs
    /// to start.
    pub async fn start_session(
        &self,
        host_id: String,
        session: NewSessionRecord,
    ) -> Result<SessionStartedRecord, KelpieError> {
        let manager = self.manager.clone();
        let session = NewSession {
            agent: session.agent,
            cwd: session.cwd,
            workspace_id: session.workspace_id,
            prompt: session.prompt,
            model: session.model,
            profile: session.profile,
        };
        self.on_runtime(async move {
            let started = manager.start_session(&host_id, &session).await?;
            Ok(SessionStartedRecord {
                pane_id: started.pane_id,
                ready: started.ready,
                prompted: started.prompted,
            })
        })
        .await
    }

    /// Closes the agent in `pane_id`: its pane, and its tab or workspace when nothing else is
    /// in it. The agent then leaves the inbox.
    pub async fn close_session(&self, host_id: String, pane_id: String) -> Result<(), KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move { Ok(manager.close(&host_id, &pane_id).await?) })
            .await
    }

    /// Sends a file to `host_id` in chunks read from `source`, saved there as a new file named
    /// after `name` (in a private temporary directory); returns its absolute path on the host.
    /// `size` (bytes), when known, lets the host refuse an oversized file before it is sent.
    pub async fn upload(
        &self,
        host_id: String,
        name: String,
        size: Option<u64>,
        source: Arc<dyn UploadSource>,
    ) -> Result<String, KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move {
            let chunks = Box::new(SourceAdapter(source.clone()));
            let progress = move |sent| source.on_progress(sent);
            Ok(manager
                .upload(&host_id, &name, size, chunks, progress)
                .await?
                .path)
        })
        .await
    }

    /// Sends `host_id`'s notifications to `subscription` from now on (`None`: stop). Remembered
    /// for the host's future connections and sent at once if it is connected; the outcome shows
    /// in the host's `push` status.
    pub fn set_push(
        &self,
        host_id: String,
        subscription: Option<PushSubscriptionRecord>,
    ) -> Result<(), KelpieError> {
        let subscription = subscription.map(|s| PushSubscription {
            endpoint: s.endpoint,
            p256dh: s.p256dh,
            auth: s.auth,
        });
        Ok(self.manager.set_push(&host_id, subscription)?)
    }

    /// Asks `host_id` to send this phone a test notification now.
    pub async fn test_push(&self, host_id: String) -> Result<(), KelpieError> {
        let manager = self.manager.clone();
        self.on_runtime(async move { Ok(manager.test_push(&host_id).await?) })
            .await
    }

    /// Types `text` (if any), then presses `keys` in a pane.
    pub async fn send_input(
        &self,
        host_id: String,
        pane_id: String,
        text: Option<String>,
        keys: Vec<String>,
    ) -> Result<(), KelpieError> {
        if let Some(bad) = keys.iter().find(|k| !kelpie_proto::keys::is_valid_key(k)) {
            return Err(KelpieError::Invalid(format!("unsupported key {bad:?}")));
        }
        let manager = self.manager.clone();
        self.on_runtime(async move {
            Ok(manager
                .input(&host_id, &pane_id, &PaneInput { text, keys })
                .await?)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_becomes_a_host_record() {
        use kelpie_proto::pairing::{PairingHop, SshPairing};
        let hop = |host: &str, pq| PairingHop {
            host: host.into(),
            port: 22,
            user: "ann".into(),
            host_key: "SHA256:k".into(),
            pq,
        };
        let text = Pairing {
            host_id: "id1".into(),
            label: "devbox".into(),
            ssh: SshPairing {
                host: hop("devbox", true),
                socket: "/run/k.sock".into(),
                jumps: vec![hop("jump", false)],
            },
        }
        .encode();
        let record = parse_pairing(text).unwrap();
        assert_eq!(record.id, "id1");
        assert_eq!(record.hops[0].host, "jump");
        assert!(!record.hops[0].require_pq);
        assert_eq!(record.hops[1].host, "devbox");
        assert!(record.hops[1].require_pq);
        assert!(parse_pairing("hello".into()).is_err());
    }

    #[test]
    fn device_keys_and_qr_codes() {
        let key = generate_device_key("pixel".into()).unwrap();
        let again = device_key_info(key.private_openssh.clone()).unwrap();
        assert_eq!(key.fingerprint, again.fingerprint);
        let qr = qr_code(key.public_openssh).unwrap();
        assert_eq!(qr.modules.len(), (qr.size * qr.size) as usize);
        assert!(is_valid_key("ctrl+c".into()));
        assert!(!is_valid_key("pagedown".into()));
    }

    #[test]
    fn push_notices_decode_for_the_app() {
        let notice = PushNotice::Clear {
            host_id: "h".into(),
            pane_id: "w1:p1".into(),
        };
        assert_eq!(
            decode_push_notice(serde_json::to_vec(&notice).unwrap()),
            Some(PushNoticeRecord::Clear {
                host_id: "h".into(),
                pane_id: "w1:p1".into()
            })
        );
        assert_eq!(decode_push_notice(br#"{"type":"later"}"#.to_vec()), None);
        assert_eq!(decode_push_notice(b"not json".to_vec()), None);
    }

    #[test]
    fn rejects_bad_device_keys_and_qr_payloads() {
        assert!(matches!(
            device_key_info("not a key".into()),
            Err(KelpieError::Invalid(_))
        ));
        match qr_code("x".repeat(4096)) {
            Err(KelpieError::Invalid(message)) => {
                assert!(message.contains("too long"), "{message}")
            }
            other => panic!("{other:?}"),
        }
    }
}
