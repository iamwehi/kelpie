//! The bridge over SSH, against real unprivileged OpenSSH servers on localhost:
//! `cargo test -p kelpie-bridge --test ssh -- --ignored`.
//!
//! Needs an OpenSSH `sshd` (`$SSHD_BIN`, default `/usr/sbin/sshd`). Each test runs its own
//! servers on random localhost ports, with generated host keys. Device keys are always added by
//! the bridge's own `devices::authorize`, so the restriction it writes is what gets tested.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use kelpie_bridge::{
    BridgeOptions, devices,
    pair::{self, PairOptions},
};
use kelpie_core::{
    BridgeClient,
    hosts::{HostAgent, HostConfig, HostManager, HostState, HostStatus, Listener, Transport},
    ssh::{ClientKey, DevicePublicKey, Hop, HopSpec, PQ_KEX, SshConnector, SshError, SshTarget},
};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::pairing::Pairing;
use kelpie_proto::{AgentStatus, Event};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

struct Sshd {
    authorized_keys: PathBuf,
    child: tokio::process::Child,
    config: PathBuf,
    log: PathBuf,
    port: u16,
    host_key: String,
}

impl Sshd {
    async fn start(dir: &Path, name: &str, device: &ClientKey, extra: &str) -> Self {
        Self::start_authorizing(dir, name, Some(device), extra).await
    }

    async fn start_authorizing(
        dir: &Path,
        name: &str,
        device: Option<&ClientKey>,
        extra: &str,
    ) -> Self {
        let host = ClientKey::generate(name).unwrap();
        let key_path = dir.join(format!("{name}_host_key"));
        write_private(&key_path, &host.to_openssh());
        let authorized = dir.join(format!("{name}_authorized_keys"));
        std::fs::write(&authorized, "").unwrap();
        if let Some(device) = device {
            let key = DevicePublicKey::parse(&device.public_openssh()).unwrap();
            devices::authorize(&authorized, &key).unwrap();
        }
        let port = free_port();
        let config = dir.join(format!("{name}_sshd_config"));
        std::fs::write(
            &config,
            format!(
                // sshd uses the first value it reads for each option, so `extra` goes first.
                "{extra}\nListenAddress 127.0.0.1\nPort {port}\nHostKey {}\nPidFile none\n\
                 AuthorizedKeysFile {}\nStrictModes no\nUsePAM no\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPubkeyAuthentication yes\n\
                 AllowTcpForwarding yes\nAllowStreamLocalForwarding yes\nLogLevel VERBOSE\n",
                key_path.display(),
                authorized.display()
            ),
        )
        .unwrap();
        let mut sshd = Self {
            authorized_keys: authorized,
            child: spawn_sshd(&config, &dir.join(format!("{name}.log"))),
            config,
            log: dir.join(format!("{name}.log")),
            port,
            host_key: host.fingerprint(),
        };
        sshd.wait_ready().await;
        sshd
    }

    async fn restart(&mut self) {
        self.child.kill().await.unwrap();
        self.child = spawn_sshd(&self.config, &self.log);
        self.wait_ready().await;
    }

    /// Waits for sshd to log that it listens. (Probing the port instead would count as a
    /// connection without authentication, which OpenSSH ≥ 9.8 penalises per source address.)
    async fn wait_ready(&mut self) {
        for _ in 0..400 {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("sshd exited ({status}):\n{}", self.log());
            }
            if self.log().contains("Server listening on") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("sshd did not start:\n{}", self.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Whether this server offers the post-quantum key exchange (OpenSSH ≥ 9.9 by default).
    fn offers_pq(&self) -> bool {
        let out = std::process::Command::new(sshd_bin())
            .arg("-T")
            .arg("-f")
            .arg(&self.config)
            .output()
            .unwrap();
        let config = String::from_utf8_lossy(&out.stdout);
        let kex = config
            .lines()
            // Keywords are lowercase up to OpenSSH 10.5 and CamelCase from 10.6.
            .find_map(|l| {
                let (key, value) = l.split_once(' ')?;
                key.eq_ignore_ascii_case("kexalgorithms").then_some(value)
            })
            .unwrap_or_else(|| panic!("no kexalgorithms in sshd -T output:\n{config}"));
        let offers = kex.split(',').any(|k| k == PQ_KEX);
        // CI sets this where the sshd is known to be new enough, so the PQ path cannot be
        // skipped silently.
        if std::env::var("KELPIE_EXPECT_PQ").is_ok_and(|v| v == "1") {
            assert!(
                offers,
                "KELPIE_EXPECT_PQ is set but sshd offers only: {kex}"
            );
        }
        offers
    }

    fn hop(&self, require_pq: bool) -> Hop {
        Hop {
            host: "127.0.0.1".into(),
            port: self.port,
            user: user(),
            host_key: self.host_key.clone(),
            require_pq,
        }
    }
}

fn sshd_bin() -> PathBuf {
    std::env::var_os("SSHD_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/sbin/sshd".into())
}

fn spawn_sshd(config: &Path, log: &Path) -> tokio::process::Child {
    tokio::process::Command::new(sshd_bin())
        .args(["-D", "-e", "-f"])
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(log).unwrap())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn sshd")
}

fn write_private(path: &Path, text: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn user() -> String {
    std::env::var("USER").expect("USER is set")
}

struct Bridge {
    _dir: tempfile::TempDir,
    herdr: FakeHerdr,
    socket: PathBuf,
    shutdown: CancellationToken,
}

impl Bridge {
    async fn start() -> Self {
        // Short base path: unix socket paths are limited to ~104 bytes on macOS.
        let dir = tempfile::Builder::new()
            .prefix("kb")
            .tempdir_in("/tmp")
            .unwrap();
        let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
        herdr.add_workspace("w1", "api");
        herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
        let socket = dir.path().join("bridge.sock");
        let options = BridgeOptions {
            host_id: "ssh-host".into(),
            host_label: "sshbox".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            sessions: Default::default(),
            uploads: Default::default(),
            transcripts: Default::default(),
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
        };
        let shutdown = CancellationToken::new();
        tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
        for _ in 0..200 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self {
            _dir: dir,
            herdr,
            socket,
            shutdown,
        }
    }

    fn target(&self, hops: Vec<Hop>) -> SshTarget {
        SshTarget {
            hops,
            socket: self.socket.to_string_lossy().into_owned(),
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn client(connector: &Arc<SshConnector>) -> BridgeClient {
    BridgeClient::new(connector.clone(), "ssh-test")
}

async fn ssh_error(connector: &SshConnector) -> SshError {
    match connector.open().await {
        Ok(_) => panic!("connection unexpectedly succeeded"),
        Err(e) => e,
    }
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn direct_connection_serves_api_and_events() {
    let dir = tempfile::tempdir().unwrap();
    let device = ClientKey::generate("phone").unwrap();
    let sshd = Sshd::start(dir.path(), "a", &device, "").await;
    let bridge = Bridge::start().await;
    let connector =
        Arc::new(SshConnector::new(bridge.target(vec![sshd.hop(false)]), device).unwrap());
    let client = client(&connector);

    let list = client.agents().await.unwrap();
    assert_eq!(list.agents.len(), 1);
    assert_eq!(list.agents[0].status, AgentStatus::Working);

    // Several requests at once share the one SSH session.
    let (a, b, c) = tokio::join!(client.info(), client.agents(), client.info());
    assert_eq!(a.unwrap().host_label, "sshbox");
    b.unwrap();
    c.unwrap();

    let mut events = client.events(Some(&list.cursor)).await.unwrap();
    bridge.herdr.set_status("w1:p1", "blocked");
    let received = timeout(Duration::from_secs(10), events.next())
        .await
        .expect("no event over SSH")
        .unwrap()
        .unwrap();
    assert!(
        matches!(&received.event, Event::Agent(a) if a.status == AgentStatus::Blocked),
        "{received:?}"
    );

    let security = connector.security().await.unwrap();
    let expected = if sshd.offers_pq() {
        PQ_KEX
    } else {
        "curve25519-sha256"
    };
    assert_eq!(security.len(), 1);
    assert_eq!(security[0].kex, expected, "sshd log:\n{}", sshd.log());
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn two_hop_jump_chain() {
    let dir = tempfile::tempdir().unwrap();
    let device = ClientKey::generate("phone").unwrap();
    let jump = Sshd::start(dir.path(), "jump", &device, "LogLevel DEBUG1").await;
    let dest = Sshd::start(dir.path(), "dest", &device, "").await;
    let bridge = Bridge::start().await;
    let target = bridge.target(vec![jump.hop(false), dest.hop(false)]);
    let connector = Arc::new(SshConnector::new(target, device).unwrap());

    let info = client(&connector).info().await.unwrap();
    assert_eq!(info.host_id, "ssh-host");
    let security = connector.security().await.unwrap();
    assert_eq!(security.len(), 2);
    assert!(security[1].hop.ends_with(&format!(":{}", dest.port)));
    // The destination is reached only through the jump host's forwarded channel.
    assert!(
        jump.log()
            .contains(&format!("target 127.0.0.1 port {}", dest.port)),
        "jump log:\n{}",
        jump.log()
    );
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn pq_policy_against_pq_and_classic_servers() {
    let dir = tempfile::tempdir().unwrap();
    let device = ClientKey::generate("phone").unwrap();
    let bridge = Bridge::start().await;

    let classic = Sshd::start(
        dir.path(),
        "classic",
        &device,
        "KexAlgorithms curve25519-sha256",
    )
    .await;
    let preferring =
        SshConnector::new(bridge.target(vec![classic.hop(false)]), device.clone()).unwrap();
    let security = preferring.security().await.unwrap();
    assert_eq!(security[0].kex, "curve25519-sha256");
    assert!(!security[0].post_quantum());

    let requiring =
        SshConnector::new(bridge.target(vec![classic.hop(true)]), device.clone()).unwrap();
    assert!(matches!(
        ssh_error(&requiring).await,
        SshError::PqUnavailable { .. }
    ));

    let modern = Sshd::start(dir.path(), "modern", &device, "").await;
    let requiring =
        SshConnector::new(bridge.target(vec![modern.hop(true)]), device.clone()).unwrap();
    if modern.offers_pq() {
        let security = requiring.security().await.unwrap();
        assert_eq!(security[0].kex, PQ_KEX);
        assert!(security[0].post_quantum());
        client(&Arc::new(requiring)).info().await.unwrap();
    } else {
        eprintln!("note: this sshd has no {PQ_KEX}; checking that PQ-only refuses it");
        assert!(matches!(
            ssh_error(&requiring).await,
            SshError::PqUnavailable { .. }
        ));
    }
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn wrong_host_key_unknown_device_and_missing_bridge_are_distinct_errors() {
    let dir = tempfile::tempdir().unwrap();
    let device = ClientKey::generate("phone").unwrap();
    let sshd = Sshd::start(dir.path(), "a", &device, "").await;
    let bridge = Bridge::start().await;

    let mut pinned = sshd.hop(false);
    pinned.host_key = ClientKey::generate("other").unwrap().fingerprint();
    let wrong_key = SshConnector::new(bridge.target(vec![pinned.clone()]), device.clone()).unwrap();
    match ssh_error(&wrong_key).await {
        SshError::HostKeyMismatch {
            expected, actual, ..
        } => {
            assert_eq!(expected, pinned.host_key);
            assert_eq!(actual, sshd.host_key);
        }
        other => panic!("expected host key mismatch, got {other}"),
    }

    let stranger = ClientKey::generate("stranger").unwrap();
    let unknown = SshConnector::new(bridge.target(vec![sshd.hop(false)]), stranger).unwrap();
    assert!(matches!(
        ssh_error(&unknown).await,
        SshError::AuthRejected { .. }
    ));

    let mut missing = bridge.target(vec![sshd.hop(false)]);
    missing.socket = "/nonexistent/kelpie/bridge.sock".into();
    let missing = SshConnector::new(missing, device).unwrap();
    assert!(matches!(
        ssh_error(&missing).await,
        SshError::TargetUnavailable { .. }
    ));
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn reconnects_after_the_server_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let device = ClientKey::generate("phone").unwrap();
    let mut sshd = Sshd::start(dir.path(), "a", &device, "").await;
    let bridge = Bridge::start().await;
    let connector =
        Arc::new(SshConnector::new(bridge.target(vec![sshd.hop(false)]), device).unwrap());
    let client = client(&connector);
    client.info().await.unwrap();

    sshd.restart().await;
    client.info().await.unwrap();
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn pairing_payload_alone_is_enough_to_connect() {
    let dir = tempfile::tempdir().unwrap();
    let jump = Sshd::start_authorizing(dir.path(), "jump", None, "").await;
    let dest = Sshd::start_authorizing(dir.path(), "dest", None, "").await;
    let bridge = Bridge::start().await;

    // On the machine: `kelpie-bridge pair --host 127.0.0.1 --port … --via 127.0.0.1:…`
    // (the jump host's key is learned by probing it).
    let options = PairOptions {
        host_id: "ssh-host".into(),
        label: "sshbox".into(),
        socket: bridge.socket.clone(),
        host: "127.0.0.1".into(),
        port: dest.port,
        user: user(),
        jumps: vec![HopSpec::parse(&format!("127.0.0.1:{}", jump.port)).unwrap()],
    };
    let text = pair::prepare(&options).await.unwrap().encode();

    // On the phone: decode the scanned text and make a key.
    let pairing = Pairing::decode(&text).unwrap();
    assert_eq!(pairing.ssh.host.host_key, dest.host_key);
    assert_eq!(pairing.ssh.jumps[0].host_key, jump.host_key);
    assert_eq!(pairing.ssh.host.pq, dest.offers_pq());
    let phone = ClientKey::generate("pixel").unwrap();
    let target = SshTarget::from_pairing(&pairing.ssh);
    let connector = Arc::new(SshConnector::new(target, phone.clone()).unwrap());
    assert!(matches!(
        ssh_error(&connector).await,
        SshError::AuthRejected { .. }
    ));

    // Back on the machine: the key pasted into `pair` (and onto the jump host).
    let key = DevicePublicKey::parse(&phone.public_openssh()).unwrap();
    for sshd in [&jump, &dest] {
        devices::authorize(&sshd.authorized_keys, &key).unwrap();
    }
    let info = client(&connector).info().await.unwrap();
    assert_eq!(info.host_id, pairing.host_id);
    let security = connector.security().await.unwrap();
    assert_eq!(security[1].post_quantum(), dest.offers_pq());
}

#[derive(Default)]
struct States(std::sync::Mutex<Vec<HostState>>, tokio::sync::Notify);

impl Listener for States {
    fn hosts_changed(&self, hosts: Vec<HostState>) {
        *self.0.lock().unwrap() = hosts;
        self.1.notify_waiters();
    }
    fn agents_changed(&self, _: Vec<HostAgent>) {}
}

impl States {
    async fn wait_for(&self, status: HostStatus) {
        let wait = async {
            loop {
                let notified = self.1.notified();
                if self.0.lock().unwrap().first().map(|h| &h.status) == Some(&status) {
                    return;
                }
                notified.await;
            }
        };
        if timeout(Duration::from_secs(15), wait).await.is_err() {
            panic!("expected {status:?}, have {:?}", self.0.lock().unwrap());
        }
    }
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn an_unauthorized_phone_waits_then_connects_once_authorized() {
    let dir = tempfile::tempdir().unwrap();
    let sshd = Sshd::start_authorizing(dir.path(), "dest", None, "").await;
    let bridge = Bridge::start().await;
    let phone = ClientKey::generate("pixel").unwrap();
    let states = Arc::new(States::default());
    let manager = HostManager::new(
        phone.clone(),
        "pixel",
        states.clone(),
        tokio::runtime::Handle::current(),
    );
    manager
        .set_hosts(vec![HostConfig {
            id: "ssh-host".into(),
            label: "sshbox".into(),
            transport: Transport::Ssh(bridge.target(vec![sshd.hop(false)])),
        }])
        .unwrap();
    manager.start();
    states.wait_for(HostStatus::Unauthorized).await;

    let key = DevicePublicKey::parse(&phone.public_openssh()).unwrap();
    devices::authorize(&sshd.authorized_keys, &key).unwrap();
    manager.refresh();
    states.wait_for(HostStatus::Connected).await;
    assert_eq!(
        states.0.lock().unwrap()[0].post_quantum,
        Some(sshd.offers_pq())
    );
    manager.stop();
}

#[tokio::test]
#[ignore = "needs OpenSSH sshd"]
async fn pairing_reports_a_stopped_sshd() {
    let bridge = Bridge::start().await;
    let options = PairOptions {
        host_id: "h".into(),
        label: "l".into(),
        socket: bridge.socket.clone(),
        host: "127.0.0.1".into(),
        port: free_port(),
        user: user(),
        jumps: vec![],
    };
    assert!(matches!(
        pair::prepare(&options).await,
        Err(pair::PairError::SshdNotRunning { .. })
    ));
}
