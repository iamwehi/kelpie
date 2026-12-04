//! `Client` against the fake herdr server.

use kelpie_herdr::{
    CallError, Client, StreamError,
    fake::FakeHerdr,
    generated::{event::EventData, request::Subscription, subscription_event::AgentStatus},
    wire::Event,
};

fn setup() -> (tempfile::TempDir, FakeHerdr, Client) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHerdr::start(dir.path().join("herdr.sock"));
    let client = Client::new(fake.path());
    (dir, fake, client)
}

#[tokio::test]
async fn calls_return_typed_results_and_errors() {
    let (_dir, fake, client) = setup();
    fake.add_workspace("w1", "api");
    fake.add_pane("w1:p1", "w1", Some("claude"), "working");

    let pong = client.ping().await.unwrap();
    assert_eq!((pong.version.as_str(), pong.protocol), ("0.9.5", 22));

    let snapshot = client.snapshot().await.unwrap();
    assert_eq!(snapshot.panes.len(), 1);
    assert_eq!(snapshot.workspaces[0].label, "api");

    assert_eq!(
        client.pane_get("w1:p1").await.unwrap().agent.as_deref(),
        Some("claude")
    );
    match client.pane_get("w9:p9").await {
        Err(CallError::Herdr(e)) => assert_eq!(e.code, "pane_not_found"),
        other => panic!("expected pane_not_found, got {other:?}"),
    }
    // One connection per request.
    assert_eq!(
        fake.methods(),
        ["ping", "session.snapshot", "pane.get", "pane.get"]
    );
}

#[tokio::test]
async fn unknown_agent_status_is_treated_as_unknown() {
    let (_dir, fake, client) = setup();
    fake.add_workspace("w1", "api");
    fake.add_pane("w1:p1", "w1", Some("claude"), "confused");

    assert_eq!(
        client
            .pane_get("w1:p1")
            .await
            .unwrap()
            .agent_status
            .to_string(),
        "unknown"
    );
    let snapshot = client.snapshot().await.unwrap();
    assert_eq!(snapshot.panes[0].agent_status.to_string(), "unknown");

    let mut status = client
        .subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: None,
        }])
        .await
        .unwrap();
    fake.set_status("w1:p1", "brand-new");
    let Event::AgentStatusChanged(event) = status.next().await.unwrap() else {
        panic!()
    };
    assert_eq!(event.agent_status, AgentStatus::Unknown);
}

#[tokio::test]
async fn connect_failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::new(dir.path().join("missing.sock"));
    assert!(matches!(
        client.ping().await,
        Err(CallError::Connect { .. })
    ));
}

#[tokio::test]
async fn subscriptions_stream_events_until_closed() {
    let (_dir, fake, client) = setup();
    fake.add_workspace("w1", "api");
    fake.add_pane("w1:p1", "w1", Some("claude"), "working");

    let mut lifecycle = client
        .subscribe(vec![Subscription::PaneClosed])
        .await
        .unwrap();
    let mut status = client
        .subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p1".into(),
            agent_status: None,
        }])
        .await
        .unwrap();

    fake.set_status("w1:p1", "blocked");
    let Event::AgentStatusChanged(e) = status.next().await.unwrap() else {
        panic!()
    };
    assert_eq!(e.agent_status, AgentStatus::Blocked);

    fake.close_pane("w1:p1");
    let Event::Lifecycle(data) = lifecycle.next().await.unwrap() else {
        panic!()
    };
    assert!(matches!(*data, EventData::PaneClosed { ref pane_id, .. } if pane_id == "w1:p1"));
    assert!(matches!(status.next().await, Err(StreamError::Closed)));
}

#[tokio::test]
async fn status_subscription_for_missing_pane_is_rejected() {
    let (_dir, _fake, client) = setup();
    let result = client
        .subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: "w1:p404".into(),
            agent_status: None,
        }])
        .await;
    assert!(matches!(result, Err(CallError::Herdr(e)) if e.code == "pane_not_found"));
}

#[tokio::test]
async fn events_lost_ends_the_stream() {
    let (_dir, fake, client) = setup();
    let mut stream = client
        .subscribe(vec![Subscription::PaneCreated])
        .await
        .unwrap();
    fake.lose_events();
    assert!(matches!(stream.next().await, Err(StreamError::EventsLost)));
}
