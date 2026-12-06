//! Acceptance against a real herdr (M1 status events, M5 terminal attach):
//! `cargo test -p kelpie-bridge --test real_herdr -- --ignored`.
//!
//! Needs `herdr` (0.9.x) on `PATH` or in `$HERDR_BIN`. Runs an isolated headless server under a
//! temporary `XDG_CONFIG_HOME`, so the user's own herdr session is never touched.

use std::{process::Stdio, sync::Arc, time::Duration};

use kelpie_bridge::{
    BridgeOptions,
    config::{HerdrConfig, TerminalConfig},
    terminal::TerminalPolicy,
};
use kelpie_core::{
    BridgeClient,
    terminal::{TerminalEvent, TerminalOutput},
    transport::UnixConnector,
};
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
        backend: kelpie_bridge::backend::BackendTarget::Herdr(socket),
        api_socket: api_socket.clone(),
        event_buffer: 256,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        terminal: Default::default(),
        revoked_file: None,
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

/// A headless herdr server under its own `XDG_CONFIG_HOME`, with one workspace.
async fn herdr_server(dir: &std::path::Path) -> (Herdr, std::path::PathBuf, String) {
    let bin = std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".into());
    let server = Herdr(
        tokio::process::Command::new(bin)
            .arg("server")
            .env("XDG_CONFIG_HOME", dir)
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_SESSION")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn herdr server"),
    );
    let socket = dir.join("herdr").join("herdr.sock");
    let herdr = Client::new(&socket);
    timeout(Duration::from_secs(10), async {
        while herdr.ping().await.is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("herdr server did not start");
    herdr
        .call("workspace.create", &json!({"label": "kelpie-terminal"}))
        .await
        .unwrap();
    let pane = herdr.snapshot().await.unwrap().panes[0].pane_id.clone();
    (server, socket, pane)
}

/// Reads terminal output until it contains `needle`.
async fn read_until(output: &mut TerminalOutput, needle: &str) -> String {
    let mut seen = String::new();
    let found = timeout(Duration::from_secs(15), async {
        while !seen.contains(needle) {
            match output.next().await {
                Ok(Some(TerminalEvent::Output(data))) => seen += &String::from_utf8_lossy(&data),
                other => return Err(format!("{other:?}")),
            }
        }
        Ok(())
    })
    .await;
    match found {
        Ok(Ok(())) => seen,
        Ok(Err(end)) => panic!("terminal ended ({end}) before {needle:?}; saw {seen:?}"),
        Err(_) => panic!("no {needle:?} within 15 s; saw {seen:?}"),
    }
}

#[tokio::test]
#[ignore = "needs a herdr binary"]
async fn terminal_attaches_to_a_real_herdr_pane() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, pane) = herdr_server(dir.path()).await;
    let herdr_config = HerdrConfig {
        socket: Some(socket.clone()),
        session: None,
    };
    let api_socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    let options = BridgeOptions {
        host_id: "acceptance".into(),
        host_label: "acceptance".into(),
        backend: kelpie_bridge::backend::BackendTarget::Herdr(socket.clone()),
        api_socket: api_socket.clone(),
        event_buffer: 256,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        revoked_file: None,
        // The real `herdr terminal attach`, without --takeover, finding the server through
        // HERDR_SOCKET_PATH.
        terminal: TerminalPolicy::for_herdr(
            &TerminalConfig {
                command: Some(vec![
                    std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".into()),
                    "terminal".into(),
                    "attach".into(),
                    "{terminal_id}".into(),
                ]),
                ..TerminalConfig::default()
            },
            &herdr_config,
        ),
        push: Default::default(),
    };
    let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(api_socket)), "acceptance");
    timeout(Duration::from_secs(10), async {
        while client.info().await.is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("bridge did not come up");

    let (mut input, mut output) = client.terminal(&pane, 100, 30).await.unwrap().split();
    // Typed into the attached terminal, the command runs in the herdr pane's own shell.
    input.write(&b"echo kelpie-$((6*7))\r"[..]).await.unwrap();
    read_until(&mut output, "kelpie-42").await;
    let herdr = Client::new(&socket);
    timeout(Duration::from_secs(10), async {
        while !herdr
            .pane_read(&pane, None)
            .await
            .unwrap()
            .text
            .contains("kelpie-42")
        {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the pane's screen does not show what was typed in the attached terminal");

    // The pane takes the attached terminal's size.
    input.resize(90, 20).await.unwrap();
    timeout(Duration::from_secs(10), async {
        loop {
            let pane = herdr.pane_get(&pane).await.unwrap();
            if pane.scroll.is_some_and(|s| s.viewport_rows == 20) {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the pane did not take the new size");
    input.write(&b"stty size\r"[..]).await.unwrap();
    timeout(Duration::from_secs(10), async {
        while !herdr
            .pane_read(&pane, None)
            .await
            .unwrap()
            .text
            .contains("20 90")
        {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the pane's shell does not see the new size");

    // A second client on the same terminal, while the first is attached (no --takeover).
    let second = client.terminal(&pane, 100, 30).await.unwrap();
    let (mut second_input, mut second_output) = second.split();
    second_input
        .write(&b"echo second-$((2*3))\r"[..])
        .await
        .unwrap();
    // herdr refuses it (exit 1); the first client keeps working.
    let refused = timeout(Duration::from_secs(10), async {
        loop {
            match second_output.next().await.unwrap() {
                Some(TerminalEvent::Output(_)) => continue,
                other => return other,
            }
        }
    })
    .await
    .expect("the second attach was neither refused nor ended");
    assert_eq!(refused, Some(TerminalEvent::Exit { code: Some(1) }));
    input.write(&b"echo still-$((3*3))\r"[..]).await.unwrap();
    read_until(&mut output, "still-9").await;

    // Detaching leaves the pane (and its shell) running.
    input.close().await.unwrap();
    drop(output);
    drop(second_input);
    drop(second_output);
    sleep(Duration::from_millis(500)).await;
    assert!(
        herdr.pane_get(&pane).await.is_ok(),
        "detaching closed the pane"
    );

    shutdown.cancel();
    bridge.await.unwrap().unwrap();
}
