//! SSH transport: reaches the bridge's unix socket through `direct-streamlocal`, optionally via
//! a chain of jump hosts (`direct-tcpip` per hop).
//!
//! - Every host key is pinned by its SHA-256 fingerprint. A mismatch is a hard failure.
//! - `mlkem768x25519-sha256` (hybrid post-quantum) is offered first on every hop. For a hop with
//!   [`Hop::require_pq`], only that key exchange is offered, so the connection cannot be downgraded.
//! - One SSH session per target is kept open, and every HTTP request gets its own channel on it.
//!   A dead session is replaced on the next request.

use std::{borrow::Cow, fmt, io, sync::Arc, time::Duration};

use russh::{
    ChannelOpenFailure,
    client::{self, AuthResult, Handle},
    kex,
    keys::{
        HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate,
        ssh_key::{LineEnding, private::Ed25519Keypair},
    },
};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::transport::{BoxStream, ConnectFuture, Connector};

/// The hybrid post-quantum key exchange Kelpie prefers.
pub const PQ_KEX: &str = "mlkem768x25519-sha256";

/// Time allowed for each hop's TCP connect, handshake and authentication.
const HOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The device's SSH key (Ed25519).
#[derive(Clone)]
pub struct ClientKey(Arc<PrivateKey>);

impl fmt::Debug for ClientKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ClientKey")
            .field(&self.fingerprint())
            .finish()
    }
}

impl ClientKey {
    /// Generates a new key from the operating system's random source.
    pub fn generate(comment: &str) -> Result<Self, SshError> {
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(seed.as_mut()).map_err(|e| SshError::Key(e.to_string()))?;
        let mut key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
        key.set_comment(comment);
        Ok(Self(Arc::new(key)))
    }

    /// Parses an unencrypted OpenSSH private key. Only Ed25519 keys are accepted.
    pub fn from_openssh(text: &str) -> Result<Self, SshError> {
        let key = PrivateKey::from_openssh(text).map_err(|e| SshError::Key(e.to_string()))?;
        if key.is_encrypted() {
            return Err(SshError::Key("encrypted keys are not supported".into()));
        }
        if key.algorithm() != russh::keys::Algorithm::Ed25519 {
            return Err(SshError::Key(format!(
                "{} keys are not supported; use Ed25519",
                key.algorithm()
            )));
        }
        Ok(Self(Arc::new(key)))
    }

    /// The private key in OpenSSH format.
    pub fn to_openssh(&self) -> Zeroizing<String> {
        self.0
            .to_openssh(LineEnding::LF)
            .expect("an Ed25519 key always encodes")
    }

    /// The public key as an `authorized_keys` line.
    pub fn public_openssh(&self) -> String {
        self.0
            .public_key()
            .to_openssh()
            .expect("an Ed25519 key always encodes")
    }

    /// `SHA256:…` fingerprint of the public key.
    pub fn fingerprint(&self) -> String {
        self.0.fingerprint(HashAlg::Sha256).to_string()
    }
}

/// One SSH server on the way to the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    /// Host name or address, as seen from the previous hop (or from the device, for the first).
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Pinned host key fingerprint, `SHA256:…` as printed by `ssh-keygen -l`.
    pub host_key: String,
    /// Offer only post-quantum key exchange to this hop.
    pub require_pq: bool,
}

impl fmt::Display for Hop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "{}@[{}]:{}", self.user, self.host, self.port)
        } else {
            write!(f, "{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

/// Where a bridge is: the SSH hops (jump hosts first, the bridge's machine last) and the
/// bridge's socket path on that machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// Hops in connection order; must not be empty.
    pub hops: Vec<Hop>,
    /// Absolute path of the bridge socket on the last hop.
    pub socket: String,
}

impl SshTarget {
    /// The route a pairing payload describes. Hops whose server offered post-quantum key
    /// exchange at pairing time require it from then on.
    pub fn from_pairing(ssh: &kelpie_proto::pairing::SshPairing) -> Self {
        let hop = |h: &kelpie_proto::pairing::PairingHop| Hop {
            host: h.host.clone(),
            port: h.port,
            user: h.user.clone(),
            host_key: h.host_key.clone(),
            require_pq: h.pq,
        };
        Self {
            hops: ssh.jumps.iter().chain([&ssh.host]).map(hop).collect(),
            socket: ssh.socket.clone(),
        }
    }
}

/// The negotiated key exchange of one hop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopSecurity {
    /// The hop, as `user@host:port`.
    pub hop: String,
    /// Negotiated key exchange algorithm.
    pub kex: String,
}

impl HopSecurity {
    /// Whether the key exchange resists a future quantum computer.
    pub fn post_quantum(&self) -> bool {
        self.kex == PQ_KEX
    }
}

/// Why an SSH connection failed.
#[derive(Debug, thiserror::Error)]
pub enum SshError {
    /// The target has no hops or a relative socket path.
    #[error("invalid SSH target: {0}")]
    Target(&'static str),
    /// The device key could not be created or read.
    #[error("invalid SSH key: {0}")]
    Key(String),
    /// TCP connection to the first hop failed.
    #[error("cannot reach {hop}: {source}")]
    Unreachable {
        hop: String,
        #[source]
        source: io::Error,
    },
    /// A hop did not finish connecting in time.
    #[error("timed out connecting to {hop}")]
    Timeout { hop: String },
    /// The host key does not match the pinned fingerprint.
    #[error("host key of {hop} does not match: expected {expected}, got {actual}")]
    HostKeyMismatch {
        hop: String,
        expected: String,
        /// Fingerprint the server presented.
        actual: String,
    },
    /// The hop requires post-quantum key exchange but the server does not offer it.
    #[error("{hop} does not offer post-quantum key exchange ({PQ_KEX}), which this host requires")]
    PqUnavailable { hop: String },
    /// The server did not accept the device key.
    #[error("{hop} did not accept this device's key")]
    AuthRejected { hop: String },
    /// The server refused to forward the connection (forwarding disabled for this key or server).
    #[error("{hop} refused to forward to {target}")]
    ForwardRefused { hop: String, target: String },
    /// The server could not reach the forwarding target (for the socket: the bridge is not running).
    #[error("{hop} could not connect to {target}")]
    TargetUnavailable { hop: String, target: String },
    /// Any other SSH failure.
    #[error("SSH error with {hop}: {source}")]
    Protocol {
        hop: String,
        #[source]
        source: russh::Error,
    },
}

pub struct SshConnector {
    target: SshTarget,
    key: ClientKey,
    session: Mutex<Option<Arc<Session>>>,
}

impl fmt::Debug for SshConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshConnector")
            .field("target", &self.target)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

struct Session {
    /// One handle per hop; the last is the bridge's machine. Earlier handles carry the later
    /// sessions' streams, so all must stay alive.
    handles: Vec<Handle<HopHandler>>,
    security: Vec<HopSecurity>,
}

impl Session {
    fn is_closed(&self) -> bool {
        self.handles.iter().any(Handle::is_closed)
    }
}

impl SshConnector {
    /// A connector for `target`, authenticating with `key` on every hop.
    pub fn new(target: SshTarget, key: ClientKey) -> Result<Self, SshError> {
        if target.hops.is_empty() {
            return Err(SshError::Target("no SSH hops"));
        }
        if !target.socket.starts_with('/') {
            return Err(SshError::Target("the bridge socket path must be absolute"));
        }
        Ok(Self {
            target,
            key,
            session: Mutex::new(None),
        })
    }

    /// Connects now if needed and returns the negotiated key exchange of every hop.
    pub async fn security(&self) -> Result<Vec<HopSecurity>, SshError> {
        Ok(self.session().await?.0.security.clone())
    }

    /// Opens a stream to the bridge socket on a new channel. Reconnects once if the kept session
    /// turns out to be dead.
    pub async fn open(&self) -> Result<BoxStream, SshError> {
        let (session, fresh) = self.session().await?;
        match self.open_on(&session).await {
            Err(SshError::Protocol { .. }) if !fresh => {
                self.forget(&session).await;
                let (session, _) = self.session().await?;
                self.open_on(&session).await
            }
            result => result,
        }
    }

    async fn open_on(&self, session: &Session) -> Result<BoxStream, SshError> {
        let last = self.target.hops.last().expect("checked in new");
        let handle = session.handles.last().expect("one handle per hop");
        let channel = handle
            .channel_open_direct_streamlocal(self.target.socket.as_str())
            .await
            .map_err(|e| channel_error(e, last, &self.target.socket))?;
        Ok(Box::new(channel.into_stream()))
    }

    /// The live session, establishing one if there is none; `true` if it was just established.
    async fn session(&self) -> Result<(Arc<Session>, bool), SshError> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref().filter(|s| !s.is_closed()) {
            return Ok((session.clone(), false));
        }
        let session = Arc::new(self.establish().await?);
        *slot = Some(session.clone());
        Ok((session, true))
    }

    async fn forget(&self, dead: &Arc<Session>) {
        let mut slot = self.session.lock().await;
        if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, dead)) {
            *slot = None;
        }
    }

    async fn establish(&self) -> Result<Session, SshError> {
        let mut handles: Vec<Handle<HopHandler>> = Vec::with_capacity(self.target.hops.len());
        let mut security = Vec::with_capacity(self.target.hops.len());
        for (i, hop) in self.target.hops.iter().enumerate() {
            let previous = i
                .checked_sub(1)
                .map(|p| (&self.target.hops[p], &handles[p]));
            let (handle, kex) = tokio::time::timeout(HOP_TIMEOUT, self.connect_hop(hop, previous))
                .await
                .map_err(|_| SshError::Timeout {
                    hop: hop.to_string(),
                })??;
            tracing::debug!(%hop, kex, "SSH hop connected");
            security.push(HopSecurity {
                hop: hop.to_string(),
                kex,
            });
            handles.push(handle);
        }
        Ok(Session { handles, security })
    }

    async fn connect_hop(
        &self,
        hop: &Hop,
        previous: Option<(&Hop, &Handle<HopHandler>)>,
    ) -> Result<(Handle<HopHandler>, String), SshError> {
        let handler = HopHandler::new(hop);
        let state = handler.state.clone();
        let config = Arc::new(client_config(hop));
        let protocol = |source| SshError::Protocol {
            hop: hop.to_string(),
            source,
        };
        let connected = match previous {
            None => {
                let tcp = tokio::net::TcpStream::connect((hop.host.as_str(), hop.port))
                    .await
                    .map_err(|source| SshError::Unreachable {
                        hop: hop.to_string(),
                        source,
                    })?;
                tcp.set_nodelay(true)
                    .map_err(|source| SshError::Unreachable {
                        hop: hop.to_string(),
                        source,
                    })?;
                client::connect_stream(config, tcp, handler).await
            }
            Some((previous_hop, previous)) => {
                let target = format!("{}:{}", hop.host, hop.port);
                let channel = previous
                    .channel_open_direct_tcpip(
                        hop.host.as_str(),
                        u32::from(hop.port),
                        "127.0.0.1",
                        0,
                    )
                    .await
                    .map_err(|e| channel_error(e, previous_hop, &target))?;
                client::connect_stream(config, channel.into_stream(), handler).await
            }
        };
        let mut handle = connected.map_err(|e| match e {
            HandlerError::HostKey { expected, actual } => SshError::HostKeyMismatch {
                hop: hop.to_string(),
                expected,
                actual,
            },
            HandlerError::Ssh(russh::Error::NoCommonAlgo {
                kind: russh::AlgorithmKind::Kex,
                ..
            }) if hop.require_pq => SshError::PqUnavailable {
                hop: hop.to_string(),
            },
            HandlerError::Ssh(e) => protocol(e),
        })?;
        let kex = state
            .lock()
            .expect("handler state lock")
            .kex
            .clone()
            .ok_or_else(|| protocol(russh::Error::Kex))?;
        if hop.require_pq && kex != PQ_KEX {
            // Defence in depth: only the PQ algorithm was offered, so this cannot happen.
            return Err(SshError::PqUnavailable {
                hop: hop.to_string(),
            });
        }
        let auth = handle
            .authenticate_publickey(
                hop.user.as_str(),
                PrivateKeyWithHashAlg::new(self.key.0.clone(), None),
            )
            .await
            .map_err(protocol)?;
        if !matches!(auth, AuthResult::Success) {
            return Err(SshError::AuthRejected {
                hop: hop.to_string(),
            });
        }
        Ok((handle, kex))
    }
}

/// What [`probe`] learned about an SSH server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// `SHA256:…` fingerprint of the server's Ed25519 (or ECDSA) host key.
    pub host_key: String,
    /// The key exchange negotiated with Kelpie's preferences: [`PQ_KEX`] if the server offers it.
    pub kex: String,
}

/// Connects to an SSH server without authenticating, to learn its host key and whether it offers
/// post-quantum key exchange. Used by `kelpie-bridge pair` on servers the user controls.
pub async fn probe(host: &str, port: u16) -> Result<Probe, SshError> {
    let label = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|source| SshError::Unreachable {
                hop: label.clone(),
                source,
            })?;
        let handler = HopHandler {
            pinned: None,
            state: Arc::default(),
        };
        let state = handler.state.clone();
        let handle = client::connect_stream(Arc::new(client::Config::default()), tcp, handler)
            .await
            .map_err(|e| SshError::Protocol {
                hop: label.clone(),
                source: match e {
                    HandlerError::Ssh(e) => e,
                    HandlerError::HostKey { .. } => russh::Error::UnknownKey,
                },
            })?;
        let _ = handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        let state = state.lock().expect("handler state lock");
        match (&state.host_key, &state.kex) {
            (Some(host_key), Some(kex)) => Ok(Probe {
                host_key: host_key.clone(),
                kex: kex.clone(),
            }),
            _ => Err(SshError::Protocol {
                hop: label.clone(),
                source: russh::Error::Kex,
            }),
        }
    };
    tokio::time::timeout(HOP_TIMEOUT, attempt)
        .await
        .map_err(|_| SshError::Timeout { hop: label.clone() })?
}

/// A public key accepted as a Kelpie device key (Ed25519 only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePublicKey {
    /// `ssh-ed25519 AAAA…`, without a comment.
    pub key: String,
    /// `SHA256:…` fingerprint.
    pub fingerprint: String,
    /// The key's comment (may be empty).
    pub comment: String,
}

impl DevicePublicKey {
    /// Parses one `authorized_keys`-style line (`ssh-ed25519 AAAA… [comment]`).
    pub fn parse(line: &str) -> Result<Self, SshError> {
        let key = russh::keys::PublicKey::from_openssh(line.trim())
            .map_err(|e| SshError::Key(e.to_string()))?;
        if key.algorithm() != russh::keys::Algorithm::Ed25519 {
            return Err(SshError::Key(format!(
                "{} keys are not device keys; Kelpie devices use Ed25519",
                key.algorithm()
            )));
        }
        let comment = key.comment().to_string();
        let mut bare = key.clone();
        bare.set_comment("");
        Ok(Self {
            key: bare
                .to_openssh()
                .expect("an Ed25519 key always encodes")
                .trim_end()
                .to_owned(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            comment,
        })
    }
}

/// A hop as written on a command line: `[user@]host[:port][=SHA256:…]`, IPv6 hosts in brackets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopSpec {
    pub user: Option<String>,
    pub host: String,
    /// TCP port (default 22).
    pub port: u16,
    /// Pinned host key fingerprint, if given.
    pub host_key: Option<String>,
}

impl HopSpec {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let bad = |why: &str| format!("invalid hop {spec:?}: {why}");
        let (address, host_key) = match spec.split_once('=') {
            Some((address, key)) if key.starts_with("SHA256:") => (address, Some(key.to_owned())),
            Some(_) => return Err(bad("the host key fingerprint must start with SHA256:")),
            None => (spec, None),
        };
        let (user, host_port) = match address.rsplit_once('@') {
            Some(("", _)) => return Err(bad("empty user")),
            Some((user, rest)) => (Some(user.to_owned()), rest),
            None => (None, address),
        };
        let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
            let (host, after) = rest.split_once(']').ok_or_else(|| bad("unclosed ["))?;
            match after {
                "" => (host, None),
                _ => (
                    host,
                    Some(after.strip_prefix(':').ok_or_else(|| bad("junk after ]"))?),
                ),
            }
        } else {
            match host_port.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (host_port, None),
            }
        };
        let port = match port {
            Some(port) => port
                .parse()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| bad("invalid port"))?,
            None => 22,
        };
        if host.is_empty() {
            return Err(bad("empty host"));
        }
        Ok(Self {
            user,
            host: host.to_owned(),
            port,
            host_key,
        })
    }
}

impl Connector for SshConnector {
    fn connect(&self) -> ConnectFuture<'_> {
        Box::pin(async move { self.open().await.map_err(io::Error::other) })
    }
}

fn channel_error(error: russh::Error, hop: &Hop, target: &str) -> SshError {
    match error {
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => {
            SshError::ForwardRefused {
                hop: hop.to_string(),
                target: target.to_owned(),
            }
        }
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed) => {
            SshError::TargetUnavailable {
                hop: hop.to_string(),
                target: target.to_owned(),
            }
        }
        source => SshError::Protocol {
            hop: hop.to_string(),
            source,
        },
    }
}

fn client_config(hop: &Hop) -> client::Config {
    let mut config = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    };
    if hop.require_pq {
        config.preferred.kex = Cow::Owned(vec![
            kex::MLKEM768X25519_SHA256,
            kex::EXTENSION_SUPPORT_AS_CLIENT,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        ]);
    }
    config
}

#[derive(Debug, Default)]
struct HopState {
    kex: Option<String>,
    host_key: Option<String>,
}

struct HopHandler {
    /// Pinned fingerprint; `None` accepts any key (only for [`probe`], which never authenticates).
    pinned: Option<String>,
    state: Arc<std::sync::Mutex<HopState>>,
}

impl HopHandler {
    fn new(hop: &Hop) -> Self {
        Self {
            pinned: Some(hop.host_key.clone()),
            state: Arc::default(),
        }
    }
}

#[derive(Debug)]
enum HandlerError {
    HostKey { expected: String, actual: String },
    Ssh(russh::Error),
}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        Self::Ssh(e)
    }
}

impl client::Handler for HopHandler {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // No host-key certificates are requested, so a certificate is never expected here.
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            return Ok(false);
        };
        let actual = key.fingerprint(HashAlg::Sha256).to_string();
        self.state.lock().expect("handler state lock").host_key = Some(actual.clone());
        match &self.pinned {
            None => Ok(true),
            Some(expected) if *expected == actual => Ok(true),
            Some(expected) => Err(HandlerError::HostKey {
                expected: expected.clone(),
                actual,
            }),
        }
    }

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        names: &russh::Names,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.state.lock().expect("handler state lock").kex = Some(names.kex.as_ref().to_owned());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_round_trips_and_has_stable_fingerprint() {
        let key = ClientKey::generate("kelpie-test").unwrap();
        let again = ClientKey::from_openssh(&key.to_openssh()).unwrap();
        assert_eq!(key.fingerprint(), again.fingerprint());
        assert!(key.public_openssh().starts_with("ssh-ed25519 "));
        assert!(key.public_openssh().ends_with(" kelpie-test"));
        assert!(key.fingerprint().starts_with("SHA256:"));
        assert!(!format!("{key:?}").contains("PRIVATE"));
    }

    #[test]
    fn parses_hop_specs() {
        let h = HopSpec::parse("ann@box.lan:2222=SHA256:abc+/x").unwrap();
        assert_eq!(h.user.as_deref(), Some("ann"));
        assert_eq!((h.host.as_str(), h.port), ("box.lan", 2222));
        assert_eq!(h.host_key.as_deref(), Some("SHA256:abc+/x"));
        let h = HopSpec::parse("[fd00::1]:2200").unwrap();
        assert_eq!((h.user, h.host.as_str(), h.port), (None, "fd00::1", 2200));
        assert_eq!(HopSpec::parse("[fd00::1]").unwrap().port, 22);
        for bad in ["ann@h=MD5:aa", "h:x", "h:0", "@h", "", "[::1", "[::1]x"] {
            assert!(HopSpec::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn device_public_keys_are_ed25519_only() {
        let key = ClientKey::generate("pixel 9").unwrap();
        let parsed = DevicePublicKey::parse(&format!("  {}\n", key.public_openssh())).unwrap();
        assert_eq!(parsed.fingerprint, key.fingerprint());
        assert_eq!(parsed.comment, "pixel 9");
        assert_eq!(parsed.key.split(' ').count(), 2);
        let ecdsa = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=";
        assert!(DevicePublicKey::parse(ecdsa).is_err());
        assert!(DevicePublicKey::parse("ssh-ed25519 garbage").is_err());
    }

    #[test]
    fn rejects_bad_targets() {
        let key = ClientKey::generate("t").unwrap();
        let hop = Hop {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            host_key: "SHA256:x".into(),
            require_pq: false,
        };
        let no_hops = SshTarget {
            hops: vec![],
            socket: "/s".into(),
        };
        assert!(SshConnector::new(no_hops, key.clone()).is_err());
        let relative = SshTarget {
            hops: vec![hop.clone()],
            socket: "run/bridge.sock".into(),
        };
        assert!(SshConnector::new(relative, key).is_err());
        assert_eq!(hop.to_string(), "u@h:22");
    }

    #[test]
    fn pq_only_config_offers_nothing_else() {
        let mut hop = Hop {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            host_key: String::new(),
            require_pq: false,
        };
        assert_eq!(client_config(&hop).preferred.kex[0].as_ref(), PQ_KEX);
        hop.require_pq = true;
        let real: Vec<_> = client_config(&hop)
            .preferred
            .kex
            .iter()
            .map(|k| k.as_ref().to_owned())
            .filter(|k| !k.starts_with("ext-info") && !k.starts_with("kex-strict"))
            .collect();
        assert_eq!(real, [PQ_KEX]);
    }
}
