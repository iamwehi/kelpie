//! Reading an agent's conversation: fake herdr + a transcript file → bridge → HTTP → client.

use std::{fs, io::Write, path::PathBuf, sync::Arc, time::Duration};

use kelpie_bridge::{BridgeOptions, transcript::TranscriptPolicy};
use kelpie_core::{BridgeClient, ClientError, transport::UnixConnector};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::{TranscriptBranch, TranscriptItem};
use serde_json::json;
use tokio_util::sync::CancellationToken;

const SESSION: &str = "0a1b2c3d-0000-4000-8000-000000000001";

struct Env {
    dir: tempfile::TempDir,
    herdr: FakeHerdr,
    client: BridgeClient,
    shutdown: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Env {
    fn claude_dir(&self) -> PathBuf {
        self.dir.path().join("claude")
    }

    /// The transcript of [`SESSION`], in the project directory of `/work/api`.
    fn transcript_path(&self) -> PathBuf {
        let project = self.claude_dir().join("projects").join("-work-api");
        fs::create_dir_all(&project).unwrap();
        project.join(format!("{SESSION}.jsonl"))
    }

    fn append(&self, lines: &[serde_json::Value]) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.transcript_path())
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }
}

async fn start(transcripts: impl FnOnce(PathBuf) -> TranscriptPolicy) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.add_workspace("w1", "api");
    herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
    herdr.add_pane("w1:p2", "w1", Some("codex"), "idle");
    herdr.add_pane("w1:p3", "w1", None, "unknown");
    let socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "host-1".into(),
            host_label: "testbox".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            sessions: Default::default(),
            uploads: Default::default(),
            transcripts: transcripts(dir.path().join("claude")),
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
        },
        shutdown.clone(),
    ));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(socket)), "test-device");
    for _ in 0..200 {
        if client.info().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Env {
        dir,
        herdr,
        client,
        shutdown,
    }
}

fn user(text: &str) -> serde_json::Value {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

fn assistant(text: &str) -> serde_json::Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
}

fn status(e: ClientError) -> u16 {
    match e {
        ClientError::Status { status, .. } => status,
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn a_conversation_is_read_and_then_followed_from_its_cursor() {
    let env = start(|dir| TranscriptPolicy::disabled().with_claude_dir(dir)).await;
    assert!(
        env.client
            .info()
            .await
            .unwrap()
            .capabilities
            .contains(&"transcripts".to_owned())
    );
    env.herdr.set_agent_session("w1:p1", "id", SESSION);
    env.append(&[
        json!({"type": "mode", "mode": "default"}),
        user("fix the test"),
        assistant("On it."),
    ]);

    let first = env.client.transcript("w1:p1", None, None).await.unwrap();
    assert_eq!(
        (first.agent.as_str(), first.session.as_str()),
        ("claude", SESSION)
    );
    assert!(first.reset && !first.truncated);
    assert_eq!(first.items.len(), 2);
    assert!(matches!(&first.items[0], TranscriptItem::User { text, .. } if text == "fix the test"));

    let idle = env
        .client
        .transcript("w1:p1", Some(&first.cursor), None)
        .await
        .unwrap();
    assert!(idle.items.is_empty() && !idle.reset);
    assert_eq!(idle.cursor, first.cursor);

    env.append(&[assistant("Done: **1 test** fixed.")]);
    let next = env
        .client
        .transcript("w1:p1", Some(&first.cursor), None)
        .await
        .unwrap();
    assert!(!next.reset);
    assert!(
        matches!(&next.items[..], [TranscriptItem::Assistant { text, .. }] if text == "Done: **1 test** fixed.")
    );

    // A cursor of another conversation (the agent was restarted or cleared) starts over.
    let other = env
        .client
        .transcript(
            "w1:p1",
            Some("ffffffff-0000-4000-8000-000000000000:10"),
            None,
        )
        .await
        .unwrap();
    assert!(other.reset);
    assert_eq!(other.items.len(), 3);
}

#[tokio::test]
async fn the_session_comes_from_a_reported_path_or_from_the_agents_process() {
    let env = start(|dir| TranscriptPolicy::disabled().with_claude_dir(dir)).await;
    env.append(&[user("hello")]);

    // Nothing reported by herdr: Claude Code's own record of the pane's process (pid 100 in the
    // fake) names the session.
    assert_eq!(
        status(
            env.client
                .transcript("w1:p1", None, None)
                .await
                .unwrap_err()
        ),
        404
    );
    let sessions = env.claude_dir().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("100.json"),
        json!({"pid": 100, "sessionId": SESSION, "cwd": "/work/api"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        env.client
            .transcript("w1:p1", None, None)
            .await
            .unwrap()
            .items
            .len(),
        1
    );

    // A reported path wins, but only inside Claude Code's projects directory.
    let outside = env.dir.path().join("outside.jsonl");
    fs::write(&outside, format!("{}\n", user("secret"))).unwrap();
    env.herdr
        .set_agent_session("w1:p1", "path", outside.to_str().unwrap());
    assert_eq!(
        status(
            env.client
                .transcript("w1:p1", None, None)
                .await
                .unwrap_err()
        ),
        404
    );
    env.herdr
        .set_agent_session("w1:p1", "path", env.transcript_path().to_str().unwrap());
    let read = env.client.transcript("w1:p1", None, None).await.unwrap();
    assert_eq!(read.session, SESSION);
    assert_eq!(read.items.len(), 1);
}

#[tokio::test]
async fn panes_without_a_readable_transcript_are_refused() {
    let env = start(|dir| TranscriptPolicy::disabled().with_claude_dir(dir)).await;
    for pane in ["w1:p2", "w1:p3", "w9:p9"] {
        assert_eq!(
            status(env.client.transcript(pane, None, None).await.unwrap_err()),
            404,
            "{pane}"
        );
    }
    drop(env);

    let off = start(|_| TranscriptPolicy::disabled()).await;
    off.herdr.set_agent_session("w1:p1", "id", SESSION);
    off.append(&[user("hello")]);
    assert_eq!(
        status(
            off.client
                .transcript("w1:p1", None, None)
                .await
                .unwrap_err()
        ),
        403
    );
    let info = off.client.info().await.unwrap();
    assert!(!info.capabilities.contains(&"transcripts".to_owned()));
}

#[tokio::test]
async fn a_pi_session_is_read_with_its_branches() {
    let env = start(|dir| TranscriptPolicy::disabled().with_pi_dir(dir.with_file_name("pi"))).await;
    env.herdr.add_pane("w1:p4", "w1", Some("pi"), "idle");
    let project = env
        .dir
        .path()
        .join("pi")
        .join("sessions")
        .join("--work-api--");
    fs::create_dir_all(&project).unwrap();
    let file = project.join("2026-12-05T10-00-00-000Z_abc.jsonl");
    let message = |id: &str, parent: Option<&str>, role: &str, text: &str| {
        json!({"type": "message", "id": id, "parentId": parent,
               "message": {"role": role, "content": [{"type": "text", "text": text}]}})
    };
    let lines = [
        json!({"type": "session", "id": "abc", "cwd": "/work/api"}),
        message("u1", None, "user", "one"),
        message("a1", Some("u1"), "assistant", "first"),
        message("u2", Some("a1"), "user", "old question"),
        message("u3", Some("a1"), "user", "new question"),
    ];
    fs::write(&file, lines.map(|l| format!("{l}\n")).concat()).unwrap();
    env.herdr
        .set_agent_session("w1:p4", "path", file.to_str().unwrap());

    let live = env.client.transcript("w1:p4", None, None).await.unwrap();
    assert_eq!(live.agent, "pi");
    assert!(live.live && live.reset);
    assert_eq!(live.items.len(), 3);
    assert_eq!(
        live.branches,
        [TranscriptBranch {
            item_id: "u3:0".into(),
            index: 1,
            leaves: vec!["u2".into(), "u3".into()],
        }]
    );
    let idle = env
        .client
        .transcript("w1:p4", Some(&live.cursor), None)
        .await
        .unwrap();
    assert!(idle.items.is_empty() && !idle.reset);

    let old = env
        .client
        .transcript("w1:p4", None, Some("u2"))
        .await
        .unwrap();
    assert!(!old.live);
    assert!(
        matches!(old.items.last(), Some(TranscriptItem::User { text, .. }) if text == "old question")
    );

    // Claude Code's transcripts are not configured in this bridge.
    assert_eq!(
        status(
            env.client
                .transcript("w1:p1", None, None)
                .await
                .unwrap_err()
        ),
        404
    );
}
