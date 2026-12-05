//! M1 acceptance against a real herdr: `cargo test -p kelpie-bridge --test real_herdr -- --ignored`.
//!
//! Needs `herdr` (0.9.x) on `PATH` or in `$HERDR_BIN`. Runs an isolated headless server under a
//! temporary `XDG_CONFIG_HOME`, so the user's own herdr session is never touched.

use std::{process::Stdio, sync::Arc, time::Duration};

use kelpie_bridge::BridgeOptions;
use kelpie_core::{BridgeClient, transport::UnixConnector};
use kelpie_herdr::Client;
use kelpie_proto::{AgentStatus, Event};
use serde_json::json;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

struct Herdr(tokio::process::Child);

impl Drop for Herdr {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

#[tokio::test]
#[ignore = "needs a herdr binary"]
async fn live_status_changes_from_real_herdr() {
    let dir = tempfile::tempdir().unwrap();
    let bin = std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".into());
    let _server = Herdr(
        tokio::process::Command::new(bin)
            .arg("server")
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_SESSION")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn herdr server"),
    );
    let socket = dir.path().join("herdr").join("herdr.sock");
    let herdr = Client::new(&socket);
    timeout(Duration::from_secs(10), async {
        while herdr.ping().await.is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("herdr server did not start");

    herdr
        .call("workspace.create", &json!({"label": "kelpie-acceptance"}))
        .await
        .unwrap();
    let pane = herdr.snapshot().await.unwrap().panes[0].pane_id.clone();

    let api_socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    let options = BridgeOptions {
        host_id: "acceptance".into(),
        host_label: "acceptance".into(),
        herdr_socket: socket,
        api_socket: api_socket.clone(),
        event_buffer: 256,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        push: Default::default(),
    };
    let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(api_socket)), "acceptance");
    let cursor = timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(list) = client.agents().await {
                return list.cursor;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("bridge did not come up");
    let mut events = client.events(Some(&cursor)).await.unwrap();

    // herdr decays a reported state back to `unknown` quickly when no real agent runs in the pane,
    // so report each state and wait for it to be streamed before reporting the next.
    for state in ["working", "blocked"] {
        let expected = if state == "working" {
            AgentStatus::Working
        } else {
            AgentStatus::Blocked
        };
        let report = json!({"pane_id": pane, "agent": "acceptance", "source": "custom:kelpie-acceptance", "state": state});
        herdr.call("pane.report_agent", &report).await.unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                match events.next().await.unwrap() {
                    Some(r) if matches!(&r.event, Event::Agent(a) if a.pane_id == pane && a.status == expected) => return,
                    Some(_) => {}
                    None => panic!("event stream ended"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {state} event from the bridge"));
    }

    shutdown.cancel();
    bridge.await.unwrap().unwrap();
}
