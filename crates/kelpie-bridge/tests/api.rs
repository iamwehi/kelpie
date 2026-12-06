//! The bridge end to end: fake herdr → bridge → HTTP over the unix socket → kelpie-core client.

use std::{path::PathBuf, sync::Arc, time::Duration};

use kelpie_bridge::BridgeOptions;
use kelpie_core::{BridgeClient, EventStream, ReceivedEvent, transport::UnixConnector};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::{Agent, AgentRemoved, AgentStatus, Event};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

struct Env {
    dir: tempfile::TempDir,
    herdr: FakeHerdr,
    client: BridgeClient,
    shutdown: CancellationToken,
    bridge: tokio::task::JoinHandle<Result<(), kelpie_bridge::ServeError>>,
}

impl Env {
    async fn start(setup: impl FnOnce(&FakeHerdr)) -> Self {
        Self::start_with(FakeHerdr::start, setup).await
    }

    async fn start_with(
        herdr: impl FnOnce(PathBuf) -> FakeHerdr,
        setup: impl FnOnce(&FakeHerdr),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let herdr = herdr(dir.path().join("herdr.sock"));
        setup(&herdr);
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
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
        };
        let shutdown = CancellationToken::new();
        let bridge = tokio::spawn(kelpie_bridge::run(options, shutdown.clone()));
        let client = BridgeClient::new(Arc::new(UnixConnector::new(api_socket)), "test-device");
        let env = Self {
            dir,
            herdr,
            client,
            shutdown,
            bridge,
        };
        env.wait_for_socket().await;
        env
    }

    async fn wait_for_socket(&self) {
        for _ in 0..200 {
            if self.client.info().await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("bridge did not come up");
    }

    async fn wait_connected(&self) {
        for _ in 0..500 {
            if self
                .client
                .info()
                .await
                .map(|i| i.herdr.connected)
                .unwrap_or(false)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("bridge did not connect to herdr");
    }

    async fn wait_watched(&self, pane: &str) {
        self.herdr
            .wait_until(&format!("status subscription for {pane}"), |h| {
                h.status_subscribers(pane) == 1
            })
            .await;
        // The bridge refreshes the pane right after the subscription starts; let that land.
        self.herdr
            .wait_until("pane.get after subscribing", |h| {
                h.methods().iter().any(|m| m == "pane.get")
            })
            .await;
    }

    async fn stop(self) {
        self.shutdown.cancel();
        timeout(Duration::from_secs(5), self.bridge)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            !self.dir.path().join("bridge").join("bridge.sock").exists(),
            "socket removed on shutdown"
        );
    }
}

async fn next_matching(
    stream: &mut EventStream,
    what: &str,
    pred: impl Fn(&Event) -> bool,
) -> ReceivedEvent {
    timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await.unwrap() {
                Some(e) if pred(&e.event) => return e,
                Some(_) => {}
                None => panic!("stream ended while waiting for {what}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn is_agent(pane: &'static str, status: AgentStatus) -> impl Fn(&Event) -> bool {
    move |e| matches!(e, Event::Agent(Agent { pane_id, status: s, .. }) if pane_id == pane && *s == status)
}

fn two_agents(h: &FakeHerdr) {
    h.add_workspace("w1", "api");
    h.add_pane("w1:p1", "w1", Some("claude"), "working");
    h.add_pane("w1:p2", "w1", Some("codex"), "blocked");
    h.add_pane("w1:p3", "w1", None, "unknown");
}

#[tokio::test]
async fn info_and_agents_reflect_herdr() {
    let env = Env::start(two_agents).await;
    env.wait_connected().await;

    let info = env.client.info().await.unwrap();
    assert_eq!(
        (
            info.api_version,
            info.host_id.as_str(),
            info.host_label.as_str()
        ),
        (1, "host-1", "testbox")
    );
    assert_eq!(info.herdr.version.as_deref(), Some("0.9.5"));

    let list = env.client.agents().await.unwrap();
    let summary: Vec<_> = list
        .agents
        .iter()
        .map(|a| (a.pane_id.as_str(), a.status, a.workspace_name.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("w1:p2", AgentStatus::Blocked, "api"),
            ("w1:p1", AgentStatus::Working, "api")
        ]
    );
    env.stop().await;
}

#[tokio::test]
async fn status_changes_stream_live_and_resume_from_cursor() {
    let env = Env::start(two_agents).await;
    env.wait_connected().await;
    env.wait_watched("w1:p1").await;

    let cursor = env.client.agents().await.unwrap().cursor;
    let mut events = env.client.events(Some(&cursor)).await.unwrap();
    env.herdr.set_status("w1:p1", "blocked");
    let blocked = next_matching(
        &mut events,
        "p1 blocked",
        is_agent("w1:p1", AgentStatus::Blocked),
    )
    .await;
    drop(events);

    // Changes while disconnected are replayed from the last id received.
    env.herdr.set_status("w1:p1", "idle");
    env.herdr.wait_until("p1 idle applied", |_| true).await;
    let mut resumed = env.client.events(blocked.id.as_deref()).await.unwrap();
    next_matching(
        &mut resumed,
        "p1 idle",
        is_agent("w1:p1", AgentStatus::Idle),
    )
    .await;
    env.stop().await;
}

#[tokio::test]
async fn events_lost_triggers_resync_from_snapshot() {
    let env = Env::start(two_agents).await;
    env.wait_connected().await;
    env.wait_watched("w1:p1").await;
    let mut events = env
        .client
        .events(Some(&env.client.agents().await.unwrap().cursor))
        .await
        .unwrap();

    // A change herdr never sends as an event: only a fresh snapshot can reveal it.
    env.herdr.set_status_silently("w1:p2", "done");
    env.herdr.lose_events();

    next_matching(
        &mut events,
        "p2 done after resync",
        is_agent("w1:p2", AgentStatus::Done),
    )
    .await;
    let snapshots = env
        .herdr
        .methods()
        .iter()
        .filter(|m| *m == "session.snapshot")
        .count();
    assert_eq!(snapshots, 2, "initial snapshot plus one after events_lost");

    // Subscriptions are re-established and live updates keep flowing.
    env.herdr
        .wait_until("resubscribed", |h| h.status_subscribers("w1:p1") == 1)
        .await;
    env.herdr.set_status("w1:p1", "blocked");
    next_matching(
        &mut events,
        "p1 blocked",
        is_agent("w1:p1", AgentStatus::Blocked),
    )
    .await;
    env.stop().await;
}

#[tokio::test]
async fn new_agent_panes_are_watched_and_closed_ones_removed() {
    let env = Env::start(|h| h.add_workspace("w1", "api")).await;
    env.wait_connected().await;
    let mut events = env
        .client
        .events(Some(&env.client.agents().await.unwrap().cursor))
        .await
        .unwrap();

    env.herdr.add_pane("w1:p5", "w1", None, "unknown");
    env.herdr.detect_agent("w1:p5", "claude");
    env.herdr
        .wait_until("watching p5", |h| h.status_subscribers("w1:p5") == 1)
        .await;
    env.herdr.set_status("w1:p5", "blocked");
    next_matching(
        &mut events,
        "p5 blocked",
        is_agent("w1:p5", AgentStatus::Blocked),
    )
    .await;

    env.herdr.close_pane("w1:p5");
    next_matching(&mut events, "p5 removed", |e| {
        *e == Event::AgentRemoved(AgentRemoved {
            pane_id: "w1:p5".into(),
        })
    })
    .await;
    env.herdr
        .wait_until("p5 watcher gone", |h| h.status_subscribers("w1:p5") == 0)
        .await;
    env.stop().await;
}

#[tokio::test]
async fn agent_exiting_mid_task_becomes_error() {
    let env = Env::start(two_agents).await;
    env.wait_connected().await;
    let mut events = env
        .client
        .events(Some(&env.client.agents().await.unwrap().cursor))
        .await
        .unwrap();
    env.herdr.release_agent("w1:p2"); // was blocked
    let error = next_matching(
        &mut events,
        "p2 error",
        is_agent("w1:p2", AgentStatus::Error),
    )
    .await;
    let Event::Agent(agent) = error.event else {
        unreachable!()
    };
    assert_eq!(
        agent.agent.as_deref(),
        Some("codex"),
        "error keeps the agent's name"
    );
    env.stop().await;
}

#[tokio::test]
async fn herdr_restart_reconnects_and_rebuilds() {
    let mut env = Env::start(two_agents).await;
    env.wait_connected().await;
    let path = env.herdr.path().to_owned();
    let mut events = env
        .client
        .events(Some(&env.client.agents().await.unwrap().cursor))
        .await
        .unwrap();

    env.herdr = FakeHerdr::start(env.dir.path().join("other.sock")); // drops the old one: herdr is gone
    next_matching(
        &mut events,
        "herdr disconnected",
        |e| matches!(e, Event::Herdr(h) if !h.connected),
    )
    .await;

    let restarted = FakeHerdr::start(&path);
    restarted.add_workspace("w1", "api");
    restarted.add_pane("w1:p1", "w1", Some("claude"), "blocked");
    env.herdr = restarted;
    next_matching(
        &mut events,
        "herdr reconnected",
        |e| matches!(e, Event::Herdr(h) if h.connected),
    )
    .await;
    let list = env.client.agents().await.unwrap();
    assert_eq!(list.agents.len(), 1);
    assert_eq!(list.agents[0].status, AgentStatus::Blocked);
    env.stop().await;
}

#[tokio::test]
async fn unusable_cursor_gets_resync_then_end_of_stream() {
    let env = Env::start(two_agents).await;
    let mut events = env.client.events(Some("0000000000000000-5")).await.unwrap();
    let first = timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        ReceivedEvent {
            id: None,
            event: Event::Resync
        }
    );
    assert!(
        timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    env.stop().await;
}

#[tokio::test]
async fn unsupported_herdr_version_is_reported_not_trusted() {
    let env = Env::start_with(
        |p| FakeHerdr::start_with_version(p, "0.10.0", 23),
        two_agents,
    )
    .await;
    for _ in 0..200 {
        let info = env.client.info().await.unwrap();
        if let Some(error) = info.herdr.error.filter(|e| e.contains("not supported")) {
            assert!(!info.herdr.connected);
            assert!(error.contains("0.10.0"));
            assert!(env.client.agents().await.unwrap().agents.is_empty());
            env.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("version error not reported");
}

#[tokio::test]
async fn unknown_paths_return_problem_json() {
    use http_body_util::{BodyExt, Empty};
    use hyper_util::rt::TokioIo;

    let env = Env::start(|_| {}).await;
    let stream = tokio::net::UnixStream::connect(env.dir.path().join("bridge").join("bridge.sock"))
        .await
        .unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let request = http::Request::get("/v1/nope")
        .header("host", "x")
        .body(Empty::<bytes::Bytes>::new())
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let problem: kelpie_proto::Problem = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        (problem.status, problem.kind.as_str()),
        (404, "about:blank")
    );
    drop(sender);
    env.stop().await;
}

fn status_of(e: kelpie_core::ClientError) -> u16 {
    match e {
        kelpie_core::ClientError::Status { status, problem } => {
            assert!(problem.is_some(), "error responses carry problem+json");
            status
        }
        other => panic!("expected an HTTP status, got {other}"),
    }
}

#[tokio::test]
async fn output_reads_the_screen_and_only_reads_history_when_asked() {
    let env = Env::start(|h| {
        h.add_workspace("w1", "api");
        h.add_pane("w1:p1", "w1", Some("claude"), "blocked");
        h.set_screen("w1:p1", "Allow edit to src/main.rs?\n> 1. Yes\n  2. No");
    })
    .await;

    let out = env.client.output("w1:p1", None).await.unwrap();
    assert_eq!(out.text, "Allow edit to src/main.rs?\n> 1. Yes\n  2. No");
    env.client.output("w1:p1", Some(200)).await.unwrap();
    let reads = env.herdr.requests("pane.read");
    assert_eq!(reads[0]["source"], "visible");
    assert!(reads[0]["lines"].is_null());
    assert_eq!(reads[1]["source"], "recent");
    assert_eq!(reads[1]["lines"], 200);

    assert_eq!(
        status_of(env.client.output("w1:p1", Some(5000)).await.unwrap_err()),
        400
    );
    assert_eq!(
        status_of(env.client.output("w9:p9", None).await.unwrap_err()),
        404
    );
    env.stop().await;
}

#[tokio::test]
async fn input_is_validated_then_forwarded() {
    use kelpie_proto::PaneInput;
    let env = Env::start(|h| {
        h.add_workspace("w1", "api");
        h.add_pane("w1:p1", "w1", Some("claude"), "blocked");
    })
    .await;

    let reply = PaneInput {
        text: Some("yes, go ahead".into()),
        keys: vec!["enter".into()],
    };
    env.client.input("w1:p1", &reply).await.unwrap();
    let keys = PaneInput {
        text: None,
        keys: vec!["C-c".into(), "up".into()],
    };
    env.client.input("w1:p1", &keys).await.unwrap();
    let sent = env.herdr.requests("pane.send_input");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["text"], "yes, go ahead");
    assert_eq!(sent[0]["keys"][0], "enter");
    assert!(sent[1]["text"].is_null());

    let bad_key = PaneInput {
        text: None,
        keys: vec!["enter".into(), "pagedown".into()],
    };
    let too_long = PaneInput {
        text: Some("x".repeat(kelpie_proto::MAX_INPUT_TEXT + 1)),
        keys: vec![],
    };
    assert_eq!(
        status_of(env.client.input("w1:p1", &bad_key).await.unwrap_err()),
        422
    );
    assert_eq!(
        status_of(
            env.client
                .input("w1:p1", &PaneInput::default())
                .await
                .unwrap_err()
        ),
        422
    );
    assert_eq!(
        status_of(env.client.input("w1:p1", &too_long).await.unwrap_err()),
        413
    );
    assert_eq!(
        status_of(env.client.input("w9:p9", &reply).await.unwrap_err()),
        404
    );
    // Rejected input never reaches herdr.
    assert_eq!(env.herdr.requests("pane.send_input").len(), 3);
    env.stop().await;
}
