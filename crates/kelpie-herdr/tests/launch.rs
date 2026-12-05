//! Starting agents against the fake herdr: ready, blocked, not installed, name taken.

use std::time::Duration;

use kelpie_herdr::{
    CallError, Client,
    fake::{FakeAgent, FakeHerdr},
    launch::{self, StartError, Started, Timing},
};

fn fast() -> Timing {
    Timing {
        poll: Duration::from_millis(5),
        shell_start: Duration::from_millis(100),
        launch: Duration::from_millis(100),
        ready: Duration::from_secs(2),
    }
}

async fn setup() -> (tempfile::TempDir, FakeHerdr, Client, String) {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.install_agent("claude", FakeAgent::Ready);
    herdr.install_agent("codex", FakeAgent::Blocked);
    let client = Client::new(herdr.path());
    let created = client
        .workspace_create("/tmp/project", "project")
        .await
        .unwrap();
    (dir, herdr, client, created.pane_id)
}

#[tokio::test]
async fn ready_agent() {
    let (_dir, herdr, client, pane) = setup().await;
    let started = launch::start(&client, "claude-1", "claude", &pane, fast())
        .await
        .unwrap();
    let Started::Ready(agent) = started else {
        panic!("expected ready, got {started:?}");
    };
    assert_eq!(agent.pane_id, pane);
    client
        .agent_prompt("claude-1", "fix the tests")
        .await
        .unwrap();
    let prompt = &herdr.requests("agent.prompt")[0];
    assert_eq!(prompt["text"], "fix the tests");
    let start = &herdr.requests("agent.start")[0];
    assert_eq!(start["kind"], "claude");
    assert_eq!(start["timeout_ms"], 2000);
}

#[tokio::test]
async fn blocked_agent_is_started_but_not_ready() {
    let (_dir, _herdr, client, pane) = setup().await;
    let started = launch::start(&client, "codex-1", "codex", &pane, fast())
        .await
        .unwrap();
    assert!(matches!(started, Started::Blocked(_)), "{started:?}");
    assert!(client.agent_prompt("codex-1", "hi").await.is_err());
}

#[tokio::test]
async fn missing_agent_fails_fast() {
    let (_dir, _herdr, client, pane) = setup().await;
    let begun = tokio::time::Instant::now();
    let err = launch::start(&client, "amp-1", "amp", &pane, fast())
        .await
        .unwrap_err();
    assert!(matches!(err, StartError::NotLaunched { .. }), "{err:?}");
    assert!(err.to_string().contains("installed"));
    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "waited for the full ready timeout"
    );
}

#[tokio::test]
async fn taken_name_is_a_herdr_error() {
    let (_dir, _herdr, client, pane) = setup().await;
    launch::start(&client, "claude-1", "claude", &pane, fast())
        .await
        .unwrap();
    let other = client.tab_create("w101", "/tmp", "two").await.unwrap();
    let err = launch::start(&client, "claude-1", "claude", &other.pane_id, fast())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, StartError::Call(CallError::Herdr(e)) if e.code == "agent_name_taken"),
        "{err:?}"
    );
}
