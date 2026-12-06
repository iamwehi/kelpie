//! Push end to end: fake herdr → bridge → a local push service, with the app's side (keys,
//! decryption) done independently here.

use std::{path::Path, sync::Arc, time::Duration};

use aes_gcm::{Aes128Gcm, KeyInit, aead::Aead};
use axum::{body::Bytes, extract::Request, http::StatusCode};
use base64ct::{Base64UrlUnpadded, Encoding};
use hkdf::Hkdf;
use kelpie_bridge::{BridgeOptions, push::PushPolicy};
use kelpie_core::{BridgeClient, ClientError, transport::UnixConnector};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::{AgentStatus, PushNotice, PushSubscription};
use p256::{PublicKey, SecretKey, elliptic_curve::sec1::ToSec1Point};
use sha2::Sha256;
use tokio::{sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;

const DEBOUNCE: Duration = Duration::from_millis(300);

/// A request the push service received.
#[derive(Debug)]
struct Received {
    path: String,
    headers: axum::http::HeaderMap,
    body: Bytes,
}

impl Received {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

/// A push service on localhost: answers 410 for paths containing `gone`, 201 otherwise.
async fn push_service() -> (String, mpsc::UnboundedReceiver<Received>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let app = axum::Router::new().fallback(move |request: Request| {
        let tx = tx.clone();
        async move {
            let path = request.uri().path().to_owned();
            let headers = request.headers().clone();
            let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                .await
                .unwrap();
            let gone = path.contains("gone");
            tx.send(Received {
                path,
                headers,
                body,
            })
            .unwrap();
            if gone {
                StatusCode::GONE
            } else {
                StatusCode::CREATED
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, rx)
}

/// What a phone holds for one subscription.
struct Device {
    client: BridgeClient,
    secret: SecretKey,
    auth: [u8; 16],
}

impl Device {
    fn new(socket: &Path, id: &str) -> Self {
        let mut bytes = [0u8; 32];
        let secret = loop {
            getrandom::fill(&mut bytes).unwrap();
            if let Ok(k) = SecretKey::from_slice(&bytes) {
                break k;
            }
        };
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        let client = BridgeClient::new(Arc::new(UnixConnector::new(socket.to_owned())), id);
        Self {
            client,
            secret,
            auth,
        }
    }

    fn public(&self) -> Vec<u8> {
        self.secret
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec()
    }

    async fn subscribe(&self, endpoint: &str) {
        self.client
            .set_push(&PushSubscription {
                endpoint: endpoint.into(),
                p256dh: Base64UrlUnpadded::encode_string(&self.public()),
                auth: Base64UrlUnpadded::encode_string(&self.auth),
            })
            .await
            .unwrap();
    }

    /// RFC 8291 decryption, as the UnifiedPush connector does it.
    fn decrypt(&self, received: &Received) -> PushNotice {
        assert_eq!(received.header("content-encoding"), "aes128gcm");
        let body = &received.body;
        let (salt, rs, idlen) = (&body[..16], &body[16..20], body[20]);
        assert_eq!(rs, 4096u32.to_be_bytes());
        assert_eq!(idlen, 65);
        let sender = &body[21..86];
        let shared = p256::ecdh::diffie_hellman(
            self.secret.to_nonzero_scalar(),
            PublicKey::from_sec1_bytes(sender).unwrap().as_affine(),
        );
        let info = [b"WebPush: info\0".as_slice(), &self.public(), sender].concat();
        let mut ikm = [0u8; 32];
        Hkdf::<Sha256>::new(Some(&self.auth), shared.raw_secret_bytes())
            .expand(&info, &mut ikm)
            .unwrap();
        let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let (mut key, mut nonce) = ([0u8; 16], [0u8; 12]);
        prk.expand(b"Content-Encoding: aes128gcm\0", &mut key)
            .unwrap();
        prk.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let mut plain = Aes128Gcm::new_from_slice(&key)
            .unwrap()
            .decrypt(&nonce.into(), &body[86..])
            .unwrap();
        assert_eq!(plain.pop(), Some(2));
        serde_json::from_slice(&plain).unwrap()
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Received>) -> Received {
    timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("a push within 10 s")
        .unwrap()
}

async fn nothing_for(rx: &mut mpsc::UnboundedReceiver<Received>, wait: Duration) {
    if let Ok(Some(r)) = timeout(wait, rx.recv()).await {
        panic!("unexpected push to {}", r.path);
    }
}

#[tokio::test]
async fn devices_get_encrypted_notices_that_follow_agents() {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.add_workspace("w1", "api");
    herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
    let socket = dir.path().join("bridge.sock");
    let options = || BridgeOptions {
        host_id: "host-1".into(),
        host_label: "testbox".into(),
        backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
        api_socket: socket.clone(),
        event_buffer: 64,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        terminal: Default::default(),
        revoked_file: None,
        push: PushPolicy::in_file(dir.path().join("push.json"))
            .with_http(true)
            .with_debounce(DEBOUNCE)
            .with_retries(vec![]),
    };
    let shutdown = CancellationToken::new();
    let bridge = tokio::spawn(kelpie_bridge::run(options(), shutdown.clone()));
    let (base, mut pushes) = push_service().await;
    let phone = Device::new(&socket, "phone");

    // The bridge announces push and its VAPID key.
    let info = timeout(Duration::from_secs(5), async {
        loop {
            match phone.client.info().await {
                Ok(info) if info.herdr.connected => return info,
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    assert!(info.capabilities.iter().any(|c| c == "push"));
    let key = info.push_key.expect("VAPID key");
    assert_eq!(key.len(), 87);

    // Not registered yet.
    assert!(matches!(
        phone.client.test_push().await,
        Err(ClientError::Status { status: 404, .. })
    ));
    phone.subscribe(&format!("{base}/up/phone")).await;

    // Test notice: signed with the announced key, high urgency.
    phone.client.test_push().await.unwrap();
    let test = next(&mut pushes).await;
    assert_eq!(test.path, "/up/phone");
    assert_eq!(test.header("urgency"), "high");
    let authorization = test.header("authorization");
    assert!(authorization.starts_with("vapid t="), "{authorization}");
    assert!(
        authorization.ends_with(&format!(", k={key}")),
        "{authorization}"
    );
    assert_eq!(
        phone.decrypt(&test),
        PushNotice::Test {
            host_id: "host-1".into(),
            host_label: "testbox".into()
        }
    );

    // Blocked for longer than the debounce: notified, with the screen's last lines.
    herdr
        .wait_until("status subscription", |h| {
            h.status_subscribers("w1:p1") == 1
        })
        .await;
    herdr.set_screen("w1:p1", "Edit src/main.rs?\n\n 1. Yes\n 2. No\n");
    herdr.set_status("w1:p1", "blocked");
    let blocked = next(&mut pushes).await;
    assert_eq!(blocked.header("urgency"), "high");
    let topic = blocked.header("topic").to_owned();
    assert_eq!(topic.len(), 22);
    match phone.decrypt(&blocked) {
        PushNotice::Agent {
            host_id,
            agent,
            excerpt,
            ..
        } => {
            assert_eq!(host_id, "host-1");
            assert_eq!(agent.pane_id, "w1:p1");
            assert_eq!(agent.status, AgentStatus::Blocked);
            assert_eq!(
                excerpt.as_deref(),
                Some("Edit src/main.rs?\n 1. Yes\n 2. No")
            );
        }
        other => panic!("{other:?}"),
    }

    // Answered: the notification is cleared, under the same topic.
    herdr.set_status("w1:p1", "working");
    let clear = next(&mut pushes).await;
    assert_eq!(clear.header("topic"), topic);
    assert_eq!(
        phone.decrypt(&clear),
        PushNotice::Clear {
            host_id: "host-1".into(),
            pane_id: "w1:p1".into()
        }
    );

    // A flicker shorter than the debounce notifies nobody.
    herdr.set_status("w1:p1", "blocked");
    tokio::time::sleep(DEBOUNCE / 3).await;
    herdr.set_status("w1:p1", "working");
    nothing_for(&mut pushes, DEBOUNCE * 3).await;

    // A second device gets its own copy; a gone endpoint is dropped.
    let tablet = Device::new(&socket, "tablet");
    tablet.subscribe(&format!("{base}/up/tablet")).await;
    let old = Device::new(&socket, "old");
    old.subscribe(&format!("{base}/up/gone")).await;
    herdr.set_status("w1:p1", "done");
    let mut paths = Vec::new();
    for _ in 0..3 {
        let received = next(&mut pushes).await;
        paths.push(received.path.clone());
        let notice = match received.path.as_str() {
            "/up/phone" => phone.decrypt(&received),
            "/up/tablet" => tablet.decrypt(&received),
            _ => old.decrypt(&received),
        };
        assert!(
            matches!(&notice, PushNotice::Agent { agent, excerpt: None, .. } if agent.status == AgentStatus::Done),
            "{notice:?}"
        );
        assert_eq!(received.header("urgency"), "normal");
    }
    paths.sort();
    assert_eq!(paths, ["/up/gone", "/up/phone", "/up/tablet"]);
    timeout(Duration::from_secs(5), async {
        while old.client.test_push().await.is_ok() || pushes.try_recv().is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the gone subscription is removed");
    while pushes.try_recv().is_ok() {}

    // Unsubscribed devices get nothing more; subscriptions survive a restart.
    phone.client.remove_push().await.unwrap();
    assert!(matches!(
        phone.client.test_push().await,
        Err(ClientError::Status { status: 404, .. })
    ));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("push.json")).unwrap())
            .unwrap();
    let devices: Vec<&String> = saved["devices"].as_object().unwrap().keys().collect();
    assert_eq!(devices, ["tablet"]);

    shutdown.cancel();
    timeout(Duration::from_secs(5), bridge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // Restarted, the bridge finds agents done and waiting: nothing new, so nobody is notified
    // (their notifications were sent before). What changes afterwards is.
    herdr.add_pane("w1:p2", "w1", Some("codex"), "blocked");
    let shutdown = CancellationToken::new();
    let bridge = tokio::spawn(kelpie_bridge::run(options(), shutdown.clone()));
    timeout(Duration::from_secs(5), async {
        while !tablet.client.info().await.is_ok_and(|i| i.herdr.connected) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    nothing_for(&mut pushes, DEBOUNCE * 3).await;
    herdr
        .wait_until("status subscription", |h| {
            h.status_subscribers("w1:p1") >= 1
        })
        .await;
    herdr.set_status("w1:p1", "blocked");
    let blocked = next(&mut pushes).await;
    assert_eq!(blocked.path, "/up/tablet");
    assert!(matches!(
        tablet.decrypt(&blocked),
        PushNotice::Agent { agent, .. } if agent.pane_id == "w1:p1" && agent.status == AgentStatus::Blocked
    ));

    shutdown.cancel();
    timeout(Duration::from_secs(5), bridge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn push_off_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    let socket = dir.path().join("bridge.sock");
    let options = BridgeOptions {
        host_id: "host-1".into(),
        host_label: "testbox".into(),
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
    let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    let phone = Device::new(&socket, "phone");
    let info = timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(info) = phone.client.info().await {
                return info;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!info.capabilities.iter().any(|c| c == "push"));
    assert_eq!(info.push_key, None);
    let refused = phone
        .client
        .set_push(&PushSubscription {
            endpoint: "https://push.example/x".into(),
            p256dh: Base64UrlUnpadded::encode_string(&phone.public()),
            auth: Base64UrlUnpadded::encode_string(&phone.auth),
        })
        .await;
    assert!(
        matches!(refused, Err(ClientError::Status { status: 403, .. })),
        "{refused:?}"
    );
    shutdown.cancel();
    timeout(Duration::from_secs(5), bridge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[derive(Default)]
struct Recorder {
    hosts: std::sync::Mutex<Vec<kelpie_core::hosts::HostState>>,
    changed: tokio::sync::Notify,
}

impl kelpie_core::hosts::Listener for Recorder {
    fn hosts_changed(&self, hosts: Vec<kelpie_core::hosts::HostState>) {
        *self.hosts.lock().unwrap() = hosts;
        self.changed.notify_waiters();
    }
    fn agents_changed(&self, _: Vec<kelpie_core::hosts::HostAgent>) {}
}

impl Recorder {
    async fn wait(&self, what: &str, pred: impl Fn(&kelpie_core::hosts::HostState) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let notified = self.changed.notified();
            if self.hosts.lock().unwrap().first().is_some_and(&pred) {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                panic!(
                    "timed out waiting for {what}: {:?}",
                    self.hosts.lock().unwrap()
                );
            }
        }
    }
}

/// The app's side: a subscription given before connecting is registered on connect, and taking
/// it back unregisters.
#[tokio::test]
async fn host_manager_registers_the_subscription_on_connect() {
    use kelpie_core::hosts::{HostConfig, HostManager, PushState, Transport};

    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    let socket = dir.path().join("bridge.sock");
    let state_file = dir.path().join("push.json");
    let options = BridgeOptions {
        host_id: "host-1".into(),
        host_label: "testbox".into(),
        backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
        api_socket: socket.clone(),
        event_buffer: 64,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        terminal: Default::default(),
        revoked_file: None,
        push: PushPolicy::in_file(&state_file)
            .with_http(true)
            .with_retries(vec![]),
    };
    let shutdown = CancellationToken::new();
    let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    while !socket.exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (base, mut pushes) = push_service().await;
    let phone = Device::new(&socket, "unused");

    let recorder = Arc::new(Recorder::default());
    let manager = HostManager::new(
        kelpie_core::ssh::ClientKey::generate("test").unwrap(),
        "phone",
        recorder.clone(),
        tokio::runtime::Handle::current(),
    );
    manager
        .set_hosts(vec![HostConfig {
            id: "host-1".into(),
            label: "Test".into(),
            transport: Transport::Local(socket.clone()),
        }])
        .unwrap();
    let subscription = kelpie_proto::PushSubscription {
        endpoint: format!("{base}/up/phone"),
        p256dh: Base64UrlUnpadded::encode_string(&phone.public()),
        auth: Base64UrlUnpadded::encode_string(&phone.auth),
    };
    manager.set_push("host-1", Some(subscription)).unwrap();
    assert!(manager.set_push("nope", None).is_err());
    manager.start();
    recorder
        .wait("registered", |h| {
            h.push == PushState::Registered && h.push_key.is_some()
        })
        .await;

    manager.test_push("host-1").await.unwrap();
    let test = next(&mut pushes).await;
    assert!(matches!(phone.decrypt(&test), PushNotice::Test { .. }));

    manager.set_push("host-1", None).unwrap();
    recorder
        .wait("unregistered", |h| h.push == PushState::Unregistered)
        .await;
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert!(saved["devices"].as_object().unwrap().is_empty(), "{saved}");

    manager.stop();
    shutdown.cancel();
    timeout(Duration::from_secs(5), bridge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
