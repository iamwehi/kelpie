//! Revoking a device end to end: the steps `kelpie-bridge devices revoke` takes, seen by a
//! running bridge and two devices.

use std::{path::Path, sync::Arc, time::Duration};

use kelpie_bridge::{
    BridgeOptions, devices,
    push::{self, PushPolicy},
    revocation,
};
use kelpie_core::{
    BridgeClient, ClientError,
    ssh::{ClientKey, DevicePublicKey},
    transport::UnixConnector,
};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::PushSubscription;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

/// A paired device: its key in `authorized_keys`, and a client sending its device id.
struct Device {
    key: DevicePublicKey,
    id: String,
    client: BridgeClient,
}

impl Device {
    fn pair(name: &str, socket: &Path, authorized_keys: &Path) -> Self {
        let key =
            DevicePublicKey::parse(&ClientKey::generate(name).unwrap().public_openssh()).unwrap();
        devices::authorize(authorized_keys, &key).unwrap();
        let id = kelpie_proto::device_id(&key.fingerprint);
        let client = BridgeClient::new(Arc::new(UnixConnector::new(socket.to_owned())), &id);
        Self { key, id, client }
    }

    async fn subscribe(&self) {
        // A P-256 point and auth secret in the subscription's encoding; never sent to.
        self.client
            .set_push(&PushSubscription {
                endpoint: format!("http://127.0.0.1:9/up/{}", self.id),
                p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            })
            .await
            .unwrap();
    }
}

async fn eventually<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    timeout(Duration::from_secs(10), async {
        while !check().await {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test]
async fn a_revoked_device_loses_notifications_connections_and_access() {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.add_workspace("w1", "api");
    herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
    let socket = dir.path().join("bridge.sock");
    let authorized_keys = dir.path().join("authorized_keys");
    let push_file = dir.path().join("push.json");
    let revoked = dir.path().join("revoked.json");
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
        push: PushPolicy::in_file(&push_file).with_http(true),
        revoked_file: Some(revoked.clone()),
    };
    let shutdown = CancellationToken::new();
    let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    let phone = Device::pair("phone", &socket, &authorized_keys);
    let tablet = Device::pair("tablet", &socket, &authorized_keys);
    eventually("the bridge", async || {
        phone.client.info().await.is_ok_and(|i| i.herdr.connected)
    })
    .await;
    phone.subscribe().await;
    tablet.subscribe().await;
    // Open once the response arrives: the bridge has registered it by then.
    let mut events = phone.client.events(None).await.unwrap();

    // What `devices revoke phone` does.
    let paired = devices::list(&authorized_keys).unwrap();
    let found = devices::find(&paired, "phone").unwrap();
    assert_eq!(found.device_id, phone.id);
    revocation::add(&revoked, found).unwrap();
    assert_eq!(
        devices::remove(&authorized_keys, &found.fingerprint).unwrap(),
        1
    );

    // Its open event stream ends, its notifications stop, its requests are refused.
    timeout(Duration::from_secs(10), async {
        while let Ok(Some(_)) = events.next().await {}
    })
    .await
    .expect("the revoked device's event stream ends");
    eventually("its push subscription to go", async || {
        !push::registered_devices(&push_file)
            .unwrap()
            .contains_key(&phone.id)
    })
    .await;
    match phone.client.info().await {
        Err(ClientError::Status { status: 403, .. }) => {}
        other => panic!("expected 403, got {other:?}"),
    }
    assert!(phone.client.events(None).await.is_err());

    // The other device carries on.
    assert!(tablet.client.info().await.is_ok());
    assert!(
        push::registered_devices(&push_file)
            .unwrap()
            .contains_key(&tablet.id)
    );
    let left = devices::list(&authorized_keys).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].fingerprint, tablet.key.fingerprint);

    // Paired again: accepted again.
    devices::authorize(&authorized_keys, &phone.key).unwrap();
    assert!(revocation::lift(&revoked, &phone.key.fingerprint).unwrap());
    eventually("the phone to be accepted again", async || {
        phone.client.info().await.is_ok()
    })
    .await;

    shutdown.cancel();
    bridge.await.unwrap().unwrap();
}
