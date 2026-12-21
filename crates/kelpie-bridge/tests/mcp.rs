//! The MCP server end to end: fake herdr → bridge → `mcp::serve` over an in-memory pipe.

use std::{sync::Arc, time::Duration};

use kelpie_bridge::{BridgeOptions, mcp};
use kelpie_core::{BridgeClient, transport::UnixConnector};
use kelpie_herdr::fake::FakeHerdr;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

struct Env {
    _dir: tempfile::TempDir,
    herdr: FakeHerdr,
    shutdown: CancellationToken,
    to_server: WriteHalf<DuplexStream>,
    from_server: BufReader<ReadHalf<DuplexStream>>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Env {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
        herdr.add_workspace("w1", "api");
        herdr.add_pane("w1:p1", "w1", Some("claude"), "working");
        herdr.add_pane("w1:p2", "w1", Some("codex"), "blocked");
        herdr.set_screen("w1:p2", "Allow this command? (y/n)");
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
                transcripts: Default::default(),
                terminal: Default::default(),
                revoked_file: None,
                push: Default::default(),
            },
            shutdown.clone(),
        ));
        let client = BridgeClient::new(Arc::new(UnixConnector::new(socket)), mcp::DEVICE_ID);
        for _ in 0..500 {
            if client.agents().await.is_ok_and(|l| l.agents.len() == 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (server_in, server_out) = tokio::io::split(theirs);
        let server = tokio::spawn(mcp::serve(client, BufReader::new(server_in), server_out));
        let (from_server, to_server) = tokio::io::split(ours);
        Self {
            _dir: dir,
            herdr,
            shutdown,
            to_server,
            from_server: BufReader::new(from_server),
            server,
        }
    }

    async fn send(&mut self, message: Value) {
        self.to_server
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn receive(&mut self) -> Value {
        let mut line = String::new();
        timeout(
            Duration::from_secs(10),
            self.from_server.read_line(&mut line),
        )
        .await
        .expect("an answer in time")
        .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        let answer = self.receive().await;
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    /// Calls a tool; its text and whether it failed.
    async fn call(&mut self, id: u64, name: &str, arguments: Value) -> (String, bool) {
        let answer = self
            .request(
                id,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        let result = &answer["result"];
        (
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("no text in {answer}"))
                .to_owned(),
            result["isError"] == true,
        )
    }
}

#[tokio::test]
async fn handshake_and_tool_list() {
    let mut env = Env::start().await;
    let hello = env
        .request(
            1,
            "initialize",
            json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
        )
        .await;
    assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(hello["result"]["serverInfo"]["name"], "kelpie-bridge");
    env.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;

    let unknown = env
        .request(2, "initialize", json!({"protocolVersion": "1999-01-01"}))
        .await;
    assert_eq!(unknown["result"]["protocolVersion"], "2025-06-18");

    assert_eq!(
        env.request(3, "ping", Value::Null).await["result"],
        json!({})
    );
    let list = env.request(4, "tools/list", Value::Null).await;
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "list_agents",
            "read_transcript",
            "read_screen",
            "wait_for_change"
        ]
    );

    assert_eq!(
        env.request(5, "resources/list", Value::Null).await["error"]["code"],
        -32601
    );
    env.send(json!("not a request")).await;
    assert_eq!(env.receive().await["error"]["code"], -32600);
    env.to_server.write_all(b"{oops\n").await.unwrap();
    assert_eq!(env.receive().await["error"]["code"], -32700);

    // Closing the input ends the server.
    env.to_server.shutdown().await.unwrap();
    let server = &mut env.server;
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn agents_and_screens_are_read() {
    let mut env = Env::start().await;
    let (text, failed) = env.call(1, "list_agents", json!({})).await;
    assert!(!failed);
    let list: Value = serde_json::from_str(&text).unwrap();
    let summary: Vec<_> = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["pane_id"].as_str().unwrap(),
                a["agent"].as_str().unwrap(),
                a["status"].as_str().unwrap(),
                a["workspace"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("w1:p2", "codex", "blocked", "api"),
            ("w1:p1", "claude", "working", "api")
        ]
    );
    assert!(list["agents"][0]["for_s"].is_u64());
    assert!(list["cursor"].is_string());

    let (screen, failed) = env
        .call(2, "read_screen", json!({"pane_id": "w1:p2"}))
        .await;
    assert!(!failed);
    assert!(screen.contains("Allow this command? (y/n)"), "{screen}");

    // Failures of the bridge are tool results the model can read; bad calls are protocol errors.
    let (message, failed) = env
        .call(3, "read_screen", json!({"pane_id": "w9:p9"}))
        .await;
    assert!(failed, "{message}");
    let (message, failed) = env
        .call(4, "read_transcript", json!({"pane_id": "w1:p1"}))
        .await;
    assert!(failed, "{message}");
    for (name, arguments) in [
        ("read_screen", json!({})),
        ("read_screen", json!({"pane_id": "w1:p2", "lines": 3})),
        ("read_transcript", json!({"pane_id": "w1:p1", "limit": 0})),
        ("wait_for_change", json!({"timeout_s": 3600})),
        ("send_input", json!({"pane_id": "w1:p2", "text": "y"})),
    ] {
        let answer = env
            .request(
                5,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        assert_eq!(answer["error"]["code"], -32602, "{name}: {answer}");
    }
}

#[tokio::test]
async fn changes_are_waited_for_from_a_cursor() {
    let mut env = Env::start().await;
    let (text, _) = env.call(1, "list_agents", json!({})).await;
    let list: Value = serde_json::from_str(&text).unwrap();

    // A change before the wait starts is not missed, thanks to the cursor.
    env.herdr.set_status("w1:p1", "done");
    let (text, failed) = env
        .call(
            2,
            "wait_for_change",
            json!({"cursor": list["cursor"], "timeout_s": 10}),
        )
        .await;
    assert!(!failed, "{text}");
    let waited: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(waited["timed_out"], false);
    assert_eq!(waited["changes"].as_array().unwrap().len(), 1, "{waited}");
    assert_eq!(waited["changes"][0]["pane_id"], "w1:p1");
    assert_eq!(waited["changes"][0]["status"], "done");

    // Nothing more happened since.
    let (text, _) = env
        .call(
            3,
            "wait_for_change",
            json!({"cursor": waited["cursor"], "timeout_s": 1}),
        )
        .await;
    let quiet: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(quiet["timed_out"], true);
    assert_eq!(quiet["changes"], json!([]));
    assert_eq!(quiet["cursor"], waited["cursor"]);

    // A cursor the bridge no longer knows asks for a fresh list.
    let (text, _) = env
        .call(
            4,
            "wait_for_change",
            json!({"cursor": "gone-1", "timeout_s": 5}),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"resync": true})
    );
}

#[tokio::test]
async fn a_waiting_call_answers_others_and_can_be_cancelled() {
    let mut env = Env::start().await;
    env.send(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "wait_for_change", "arguments": {"timeout_s": 300}}}))
        .await;
    assert_eq!(
        env.request(2, "ping", Value::Null).await["result"],
        json!({})
    );
    env.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
    )
    .await;
    // The cancelled call never answers, not even to a change it was waiting for.
    env.herdr.set_status("w1:p1", "idle");
    assert_eq!(
        env.request(3, "ping", Value::Null).await["result"],
        json!({})
    );
    let mut line = String::new();
    let late = timeout(
        Duration::from_millis(800),
        env.from_server.read_line(&mut line),
    )
    .await;
    assert!(late.is_err(), "the cancelled call answered: {line}");
}
