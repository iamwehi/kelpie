//! The UniFFI surface used by the Android app. Thin wrappers over [`crate::hosts`], [`crate::ssh`]
//! and `kelpie_proto` with FFI-friendly records.

use std::sync::Arc;

use kelpie_proto::{AgentStatus, NewSession, PaneInput, Problem, pairing::Pairing};

use crate::{
    ClientError,
    hosts::{self, HostAgent, HostConfig, HostManager, HostState, HostStatus, Transport},
    ssh::{ClientKey, Hop, SshTarget},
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
}

impl From<hosts::HostError> for KelpieError {
    fn from(e: hosts::HostError) -> Self {
        match e {
            hosts::HostError::UnknownHost(_) => Self::UnknownHost(e.to_string()),
            // The bridge's own explanation reads better than "bridge returned 422: ...".
            hosts::HostError::Client(ClientError::Status {
                problem:
                    Some(Problem {
                        detail: Some(detail),
                        ..
                    }),
                ..
            }) => Self::Request(detail),
            hosts::HostError::Client(_) => Self::Request(e.to_string()),
        }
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
    /// Every hop is post-quantum; unknown until connected.
    pub post_quantum: Option<bool>,
    /// The app may start agents on this host.
    pub sessions: bool,
    /// The app may close agents on this host.
    pub close: bool,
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
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceRecord {
    pub id: String,
    pub label: String,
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
                    post_quantum: h.post_quantum,
                    sessions: h.sessions,
                    close: h.close,
                })
                .collect(),
        );
    }

    fn agents_changed(&self, agents: Vec<HostAgent>) {
        self.0.on_agents(
            agents
                .into_iter()
                .map(|a| AgentRecord {
                    host_id: a.host_id,
                    host_label: a.host_label,
                    pane_id: a.agent.pane_id,
                    agent: a.agent.agent,
                    status: a.agent.status.into(),
                    status_since_ms: a.agent.status_since_ms,
                    workspace: a.agent.workspace_name,
                    tab: a.agent.tab_name,
                    pane_name: a.agent.pane_name,
                })
                .collect(),
        );
    }
}

/// All paired hosts: connections, inbox and pane actions.
#[derive(uniffi::Object)]
pub struct KelpieHosts {
    manager: Arc<HostManager>,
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
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().expect("runtime lives until drop")
    }

    /// Runs `f` on the manager's runtime (network I/O needs tokio) and awaits it from the
    /// caller's executor.
    async fn on_runtime<T: Send + 'static>(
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
            })
        })
        .await
    }

    /// Starts `agent` in `cwd` on `host_id`: in a new workspace, or a new tab of `workspace_id`.
    /// Sends `prompt` once the agent is ready. Takes as long as the agent needs to start.
    pub async fn start_session(
        &self,
        host_id: String,
        agent: String,
        cwd: String,
        workspace_id: Option<String>,
        prompt: Option<String>,
    ) -> Result<SessionStartedRecord, KelpieError> {
        let manager = self.manager.clone();
        let session = NewSession {
            agent,
            cwd,
            workspace_id,
            prompt,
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
