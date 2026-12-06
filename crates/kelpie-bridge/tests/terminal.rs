//! The live terminal end to end: fake herdr → bridge (a shell standing in for
//! `herdr terminal attach`, in a real pseudo-terminal) → WebSocket over the unix socket →
//! kelpie-core client.

use std::{sync::Arc, time::Duration};

use kelpie_bridge::{BridgeOptions, terminal::TerminalPolicy};
use kelpie_core::{
    BridgeClient, ClientError,
    terminal::{TerminalEvent, TerminalOutput},
    transport::UnixConnector,
};
use kelpie_herdr::fake::FakeHerdr;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(10);

/// Echoes what it is given, prints the size on `size`, exits 7 on `exit`.
const STAND_IN: &str = r#"echo "attached:$1"; stty size
while read -r line; do
  case "$line" in
    size) stty size ;;
    exit) exit 7 ;;
    *) echo "got:$line" ;;
  esac
done"#;

struct Env {
    _dir: tempfile::TempDir,
    _herdr: FakeHerdr,
    client: BridgeClient,
    shutdown: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn start(terminal: TerminalPolicy) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.add_workspace("w1", "api");
    herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
    let api_socket = dir.path().join("bridge").join("bridge.sock");
    let options = BridgeOptions {
        host_id: "host-1".into(),
        host_label: "testbox".into(),
        backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
        api_socket: api_socket.clone(),
        event_buffer: 64,
        sessions: Default::default(),
        uploads: Default::default(),
        transcripts: Default::default(),
        terminal,
        revoked_file: None,
        push: Default::default(),
    };
    let shutdown = CancellationToken::new();
    tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(api_socket)), "test-device");
    for _ in 0..200 {
        if client.info().await.is_ok() {
            return Env {
                _dir: dir,
                _herdr: herdr,
                client,
                shutdown,
            };
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("bridge did not come up");
}

fn stand_in(max_open: usize) -> TerminalPolicy {
    TerminalPolicy::with_command(
        &["/bin/sh", "-c", STAND_IN, "sh", "{terminal_id}"],
        max_open,
    )
}

/// Reads output until it contains `needle`; returns everything read.
async fn read_until(output: &mut TerminalOutput, needle: &str) -> String {
    let mut seen = String::new();
    timeout(WAIT, async {
        while !seen.contains(needle) {
            match output.next().await.unwrap() {
                Some(TerminalEvent::Output(data)) => seen += &String::from_utf8_lossy(&data),
                other => {
                    panic!("expected output containing {needle:?}, got {other:?} after {seen:?}")
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {needle:?} in {seen:?}"));
    seen
}

fn status(result: Result<impl std::fmt::Debug, ClientError>) -> u16 {
    match result {
        Err(ClientError::Status { status, .. }) => status,
        other => panic!("expected an error status, got {other:?}"),
    }
}

#[tokio::test]
async fn attaches_types_resizes_and_reports_the_exit() {
    let env = start(stand_in(4)).await;
    let info = env.client.info().await.unwrap();
    assert!(info.capabilities.iter().any(|c| c == "terminal"));

    let (mut input, mut output) = env.client.terminal("w1:p1", 80, 24).await.unwrap().split();
    // The pane's terminal id comes from herdr; the initial size from the request.
    read_until(&mut output, "attached:term_w1:p1").await;
    read_until(&mut output, "24 80").await;

    input.write(&b"hello\r"[..]).await.unwrap();
    read_until(&mut output, "got:hello").await;

    input.resize(132, 50).await.unwrap();
    input.write(&b"size\r"[..]).await.unwrap();
    read_until(&mut output, "50 132").await;

    input.write(&b"exit\r"[..]).await.unwrap();
    let exit = timeout(WAIT, async {
        loop {
            match output.next().await.unwrap() {
                Some(TerminalEvent::Output(_)) => continue,
                other => return other,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(exit, Some(TerminalEvent::Exit { code: Some(7) }));
    assert_eq!(timeout(WAIT, output.next()).await.unwrap().unwrap(), None);
}

#[tokio::test]
async fn closing_frees_the_slot_and_the_limit_is_enforced() {
    let env = start(stand_in(1)).await;
    let (input, mut output) = env.client.terminal("w1:p1", 80, 24).await.unwrap().split();
    read_until(&mut output, "attached:").await;
    assert_eq!(status(env.client.terminal("w1:p1", 80, 24).await), 429);

    input.close().await.unwrap();
    drop(output);
    // The bridge ends the attached process and frees the slot.
    let reopened = timeout(WAIT, async {
        loop {
            match env.client.terminal("w1:p1", 80, 24).await {
                Ok(stream) => return stream,
                Err(ClientError::Status { status: 429, .. }) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => panic!("{e}"),
            }
        }
    })
    .await
    .expect("slot was not freed");
    let (_input, mut output) = reopened.split();
    read_until(&mut output, "attached:").await;
}

#[tokio::test]
async fn refuses_unknown_panes_bad_sizes_and_missing_programs() {
    let env = start(stand_in(4)).await;
    assert_eq!(status(env.client.terminal("w9:p9", 80, 24).await), 404);
    assert_eq!(status(env.client.terminal("w1:p1", 0, 24).await), 400);
    assert_eq!(status(env.client.terminal("w1:p1", 80, 1000).await), 400);

    let env = start(TerminalPolicy::with_command(
        &["/nonexistent/attach", "{terminal_id}"],
        4,
    ))
    .await;
    assert_eq!(status(env.client.terminal("w1:p1", 80, 24).await), 500);
}

#[tokio::test]
async fn disabled_terminals_are_refused_and_not_advertised() {
    let env = start(TerminalPolicy::disabled()).await;
    let info = env.client.info().await.unwrap();
    assert!(!info.capabilities.iter().any(|c| c == "terminal"));
    assert_eq!(status(env.client.terminal("w1:p1", 80, 24).await), 403);
}

#[tokio::test]
async fn bridge_shutdown_closes_open_terminals() {
    let env = start(stand_in(4)).await;
    let (_input, mut output) = env.client.terminal("w1:p1", 80, 24).await.unwrap().split();
    read_until(&mut output, "attached:").await;
    env.shutdown.cancel();
    let end = timeout(WAIT, async {
        loop {
            match output.next().await {
                Ok(Some(TerminalEvent::Output(_))) => continue,
                other => return other,
            }
        }
    })
    .await
    .expect("terminal stayed open after shutdown");
    assert!(matches!(end, Ok(None) | Err(_)), "{end:?}");
}
