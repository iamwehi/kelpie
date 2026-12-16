//! The bridge on herdr-core end to end: fake herdr-core → bridge → HTTP → kelpie-core client.

use std::{fs, io::Write, path::PathBuf, sync::Arc, time::Duration};

use kelpie_bridge::{
    BridgeOptions, backend::BackendTarget, sessions::SessionPolicy, transcript::TranscriptPolicy,
};
use kelpie_core::{BridgeClient, ClientError, EventStream, transport::UnixConnector};
use kelpie_herdr::{
    hc::fake::{FakeAgent, FakeCore, FakeTerminal},
    launch::Timing,
};
use kelpie_proto::{
    Agent, AgentRemoved, AgentStatus, Event, NewSession, PaneInput, SERVER_HERDR_CORE,
    TranscriptItem,
};
use serde_json::json;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const SESSION: &str = "0a1b2c3d-0000-4000-8000-000000000001";

struct Env {
    dir: tempfile::TempDir,
    core: Option<FakeCore>,
    client: BridgeClient,
    shutdown: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Env {
    fn core(&self) -> &FakeCore {
        self.core.as_ref().unwrap()
    }

    fn claude_dir(&self) -> PathBuf {
        self.dir.path().join("claude")
    }

    /// Waits for pane `pane` to be listed as `agent` with `status`.
    async fn wait_agent(&self, pane: &str, agent: &str, status: AgentStatus) {
        for _ in 0..500 {
            if let Some(a) = self.agent(pane).await
                && a.agent.as_deref() == Some(agent)
                && a.status == status
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "{pane} never was {agent} {status:?}: {:?}",
            self.agent(pane).await
        );
    }

    async fn wait_connected(&self, connected: bool) {
        for _ in 0..500 {
            if let Ok(info) = self.client.info().await
                && info.herdr.connected == connected
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("bridge never reported connected = {connected}");
    }

    async fn agent(&self, pane: &str) -> Option<Agent> {
        self.client
            .agents()
            .await
            .unwrap()
            .agents
            .into_iter()
            .find(|a| a.pane_id == pane)
    }
}

fn layout() -> serde_json::Value {
    json!({"spaces": [
        {"id": "sp1", "name": "", "folder": "/work/kelpie",
         "tabs": [{"id": "tb1", "name": ""}, {"id": "tb2", "name": "fix login"}]},
        {"id": "sp2", "name": "Docs", "folder": "/work/docs", "tabs": [{"id": "tb3", "name": ""}]},
    ]})
}

/// Two agents and a shell in the desktop app's spaces.
fn setup(core: &FakeCore) {
    core.set_doc("herdr-app", layout());
    core.add_terminal(
        FakeTerminal::agent("t1", "sp1", "tb1", "claude-code", "working").place("Kelpie / 1"),
    );
    core.add_terminal(FakeTerminal::agent(
        "t2", "sp1", "tb2", "opencode", "blocked",
    ));
    core.add_terminal(FakeTerminal::shell("t3", "sp2", "tb3"));
}

async fn start(setup: impl FnOnce(&FakeCore)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let core = FakeCore::start(dir.path().join("core.sock"));
    setup(&core);
    let socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    let timing = Timing {
        ready: Duration::from_secs(5),
        ..Timing::default()
    };
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "host-1".into(),
            host_label: "testbox".into(),
            backend: BackendTarget::HerdrCore(core.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            sessions: SessionPolicy::default().with_timing(timing),
            uploads: Default::default(),
            transcripts: TranscriptPolicy::disabled()
                .with_claude_dir(dir.path().join("claude"))
                .with_pi_dir(dir.path().join("pi"))
                .with_nanocode_dir(dir.path().join("nanocode")),
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
        },
        shutdown.clone(),
    ));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(socket)), "test-device");
    let env = Env {
        dir,
        core: Some(core),
        client,
        shutdown,
    };
    env.wait_connected(true).await;
    env
}

async fn next_matching(
    stream: &mut EventStream,
    what: &str,
    pred: impl Fn(&Event) -> bool,
) -> Event {
    timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await.unwrap() {
                Some(e) if pred(&e.event) => return e.event,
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

fn problem(e: ClientError) -> (u16, String) {
    match e {
        ClientError::Status { status, problem } => {
            (status, problem.and_then(|p| p.detail).unwrap_or_default())
        }
        other => panic!("expected an HTTP status, got {other}"),
    }
}

#[tokio::test]
async fn agents_show_with_the_apps_names_and_follow_status() {
    let env = start(setup).await;
    let info = env.client.info().await.unwrap();
    assert_eq!(info.herdr.server.as_deref(), Some(SERVER_HERDR_CORE));
    assert_eq!(info.herdr.version.as_deref(), Some("0.1.23"));

    let list = env.client.agents().await.unwrap();
    assert_eq!(list.agents.len(), 2, "the shell is not an agent");
    // Blocked first.
    let t2 = &list.agents[0];
    assert_eq!(
        (t2.pane_id.as_str(), t2.agent.as_deref(), t2.status),
        ("t2", Some("opencode"), AgentStatus::Blocked)
    );
    assert_eq!(
        (t2.workspace_name.as_str(), t2.tab_name.as_str()),
        ("Kelpie", "fix login")
    );
    let t1 = &list.agents[1];
    assert_eq!(
        (
            t1.agent.as_deref(),
            t1.workspace_id.as_str(),
            t1.tab_name.as_str()
        ),
        (Some("claude"), "sp1", "1")
    );

    let mut events = env.client.events(Some(&list.cursor)).await.unwrap();
    env.core().set_status("t1", Some(("claude-code", "done")));
    next_matching(&mut events, "t1 done", is_agent("t1", AgentStatus::Done)).await;

    // The app renames the space.
    let mut renamed = layout();
    renamed["spaces"][0]["name"] = json!("Kelpie app");
    env.core().set_doc("herdr-app", renamed);
    next_matching(
        &mut events,
        "rename",
        |e| matches!(e, Event::Agent(a) if a.pane_id == "t1" && a.workspace_name == "Kelpie app"),
    )
    .await;

    // An agent appears in the shell, then quits mid-task: an error, until the terminal goes.
    env.core().set_status("t3", Some(("codex", "working")));
    let e = next_matching(
        &mut events,
        "t3 working",
        is_agent("t3", AgentStatus::Working),
    )
    .await;
    let Event::Agent(t3) = e else { unreachable!() };
    assert_eq!(
        (t3.workspace_name.as_str(), t3.tab_name.as_str()),
        ("Docs", "1")
    );
    env.core().set_status("t3", None);
    next_matching(&mut events, "t3 error", is_agent("t3", AgentStatus::Error)).await;
    env.core().remove("t3");
    next_matching(&mut events, "t3 removed", |e| {
        e == &Event::AgentRemoved(AgentRemoved {
            pane_id: "t3".into(),
        })
    })
    .await;

    // An agent that finishes idle leaves the list.
    env.core().set_status("t1", Some(("claude-code", "idle")));
    env.core().finish("t1");
    next_matching(&mut events, "t1 removed", |e| {
        e == &Event::AgentRemoved(AgentRemoved {
            pane_id: "t1".into(),
        })
    })
    .await;
}

#[tokio::test]
async fn terminals_started_outside_the_app_and_sub_agents_are_placed() {
    let env = start(|core| {
        setup(core);
        core.add_terminal(FakeTerminal {
            address: "t8".into(),
            parent: Some("t2".into()),
            status: Some(("codex".into(), "working".into())),
            ..FakeTerminal::default()
        });
        core.add_terminal(FakeTerminal {
            address: "t9".into(),
            status: Some(("pi".into(), "idle".into())),
            ..FakeTerminal::default()
        });
    })
    .await;
    let sub = env.agent("t8").await.unwrap();
    assert_eq!(
        (sub.workspace_id.as_str(), sub.tab_name.as_str()),
        ("sp1", "fix login")
    );
    let stray = env.agent("t9").await.unwrap();
    assert_eq!(stray.workspace_name, "Other terminals");
}

#[tokio::test]
async fn output_input_and_close() {
    let env = start(setup).await;
    env.core().set_screen("t2", "Allow edit? [y/n]");
    let output = env.client.output("t2", None).await.unwrap();
    assert_eq!(
        (output.pane_id.as_str(), output.text.as_str()),
        ("t2", "Allow edit? [y/n]")
    );

    // A reply goes in as a message, even to a blocked agent: the person decided.
    env.client
        .input(
            "t2",
            &PaneInput {
                text: Some("yes, go on".into()),
                keys: vec!["enter".into()],
            },
        )
        .await
        .unwrap();
    let sends = env.core().calls("terminal.send");
    assert_eq!(sends.len(), 1);
    assert_eq!(
        (&sends[0]["text"], &sends[0]["force"]),
        (&json!("yes, go on"), &json!(true))
    );
    // Keys take herdr-core's names.
    env.client
        .input(
            "t2",
            &PaneInput {
                text: None,
                keys: vec!["bs".into(), "C-c".into(), "colon".into()],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        env.core().calls("terminal.keys")[0]["keys"],
        json!(["backspace", "ctrl+c", "shift+;"])
    );
    // Text without Enter cannot be typed on herdr-core.
    let refused = env
        .client
        .input(
            "t2",
            &PaneInput {
                text: Some("half".into()),
                keys: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(problem(refused).0, 422);
    assert_eq!(
        problem(env.client.output("t77", None).await.unwrap_err()).0,
        404
    );

    // Closing a shell is refused; closing an agent ends its terminal.
    assert_eq!(problem(env.client.close("t3").await.unwrap_err()).0, 403);
    env.client.close("t2").await.unwrap();
    assert_eq!(
        env.core().calls("terminal.kill")[0]["terminal"],
        json!("t2")
    );
    assert_eq!(
        env.core().terminal("t2").unwrap()["state"],
        json!("finished")
    );
    // Blocked when it ended: an error, which the app then sees until the terminal is removed.
    for _ in 0..100 {
        if env
            .agent("t2")
            .await
            .is_some_and(|a| a.status == AgentStatus::Error)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("t2 did not become an error");
}

#[tokio::test]
async fn sessions_start_agents_in_the_apps_spaces() {
    let env = start(|core| {
        setup(core);
        core.install_agent("claude", FakeAgent::Ready);
        core.install_agent("codex", FakeAgent::Blocked);
    })
    .await;
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path().to_string_lossy().into_owned();

    let options = env.client.session_options().await.unwrap();
    // The agents installed (the app's shell finds them), and a plain shell.
    assert_eq!(options.agents, ["claude", "codex", "shell"]);
    assert!(options.directories.contains(&"/work".to_owned()));
    let spaces: Vec<(&str, &str)> = options
        .workspaces
        .iter()
        .map(|w| (w.workspace_id.as_str(), w.label.as_str()))
        .collect();
    // Named as the app shows them (its `where` label), not after the folder.
    assert_eq!(spaces, [("sp1", "Kelpie"), ("sp2", "Docs")]);

    // A new space, with a first prompt once the agent is ready.
    let started = env
        .client
        .start_session(&NewSession {
            agent: "claude".into(),
            cwd: cwd.clone(),
            workspace_id: None,
            prompt: Some("fix the tests".into()),
            model: None,
            profile: None,
        })
        .await
        .unwrap();
    assert!(started.ready && started.prompted);
    assert!(started.workspace_id.starts_with("sp") && started.workspace_id != "sp1");
    let run = &env.core().calls("terminal.run")[0];
    assert_eq!(run["cwd"], json!(cwd));
    assert_eq!(run["keep"], json!(true));
    assert_eq!(run["no_parent"], json!(true));
    assert_eq!(run["labels"]["herdr.space"], json!(started.workspace_id));
    assert!(
        run["labels"]["herdr.tab"]
            .as_str()
            .unwrap()
            .starts_with("tb")
    );
    assert_eq!(run["argv"].as_array().unwrap().last().unwrap(), "claude");
    let send = &env.core().calls("terminal.send")[0];
    assert_eq!(
        (&send["terminal"], &send["text"]),
        (&json!(started.pane_id), &json!("fix the tests"))
    );
    // It shows up as an agent.
    for _ in 0..100 {
        if env.agent(&started.pane_id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        env.agent(&started.pane_id).await.unwrap().agent.as_deref(),
        Some("claude")
    );

    // A new tab in an existing space; an agent asking a question first is not prompted.
    let started = env
        .client
        .start_session(&NewSession {
            agent: "codex".into(),
            cwd: cwd.clone(),
            workspace_id: Some("sp2".into()),
            prompt: Some("hello".into()),
            model: None,
            profile: None,
        })
        .await
        .unwrap();
    assert!(!started.ready && !started.prompted);
    assert_eq!(started.workspace_id, "sp2");
    let run = &env.core().calls("terminal.run")[1];
    assert_eq!(
        run["argv"].as_array().unwrap().last().unwrap(),
        "--no-daemon"
    );

    // Not installed, unknown space.
    let mut session = NewSession {
        agent: "gemini".into(),
        cwd: cwd.clone(),
        workspace_id: None,
        prompt: None,
        model: None,
        profile: None,
    };
    let (status, detail) = problem(env.client.start_session(&session).await.unwrap_err());
    assert_eq!(
        (status, detail.as_str()),
        (422, "gemini is not installed on this host")
    );
    session.agent = "claude".into();
    session.workspace_id = Some("sp404".into());
    assert_eq!(
        problem(env.client.start_session(&session).await.unwrap_err()).0,
        404
    );
    assert_eq!(env.core().calls("terminal.run").len(), 2);

    // A plain shell: the user's shell alone, labelled so it lists and can be closed.
    let started = env
        .client
        .start_session(&NewSession {
            agent: "shell".into(),
            cwd: cwd.clone(),
            workspace_id: Some("sp2".into()),
            prompt: None,
            model: None,
            profile: None,
        })
        .await
        .unwrap();
    assert!(started.ready && !started.prompted);
    assert_eq!(started.workspace_id, "sp2");
    let run = &env.core().calls("terminal.run")[2];
    assert_eq!(run["labels"]["kelpie.session"], json!("shell"));
    assert_eq!(run["labels"]["herdr.space"], json!("sp2"));
    assert!(run["argv"].as_array().unwrap().len() <= 2, "{run}");

    // A model, passed on the command line (as argv: no shell reads it, so `[1m]` is fine).
    let with_model = env
        .client
        .start_session(&NewSession {
            agent: "claude".into(),
            cwd: cwd.clone(),
            workspace_id: None,
            prompt: None,
            model: Some("opus[1m]".into()),
            profile: None,
        })
        .await
        .unwrap();
    assert!(with_model.ready);
    let run = &env.core().calls("terminal.run")[3];
    let argv = run["argv"].as_array().unwrap();
    assert_eq!(
        argv[argv.len() - 3..],
        [json!("claude"), json!("--model"), json!("opus[1m]")]
    );
    for _ in 0..100 {
        if env.agent(&started.pane_id).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        env.agent(&started.pane_id).await.unwrap().agent.as_deref(),
        Some("shell")
    );
    env.client.close(&started.pane_id).await.unwrap();
    assert_eq!(
        env.core().calls("terminal.kill").last().unwrap()["terminal"],
        json!(started.pane_id)
    );
}

#[tokio::test]
async fn transcripts_are_found_by_the_foreground_process() {
    let env = start(|core| {
        core.set_doc("herdr-app", layout());
        core.add_terminal(FakeTerminal {
            cwd: "/work/api".into(),
            foreground_pid: Some(321),
            ..FakeTerminal::agent("t1", "sp1", "tb1", "claude-code", "idle")
        });
        core.add_terminal(FakeTerminal::agent("t2", "sp1", "tb1", "opencode", "idle"));
        // pi, here played by this test: its session is the file it wrote since it started.
        core.add_terminal(FakeTerminal {
            cwd: "/work/api".into(),
            foreground_pid: Some(i64::from(std::process::id())),
            ..FakeTerminal::agent("t3", "sp1", "tb1", "pi", "idle")
        });
    })
    .await;
    let project = env.claude_dir().join("projects").join("-work-api");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{SESSION}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "user", "message": {"role": "user", "content": "hi"}})
        ),
    )
    .unwrap();
    let sessions = env.claude_dir().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("321.json"),
        json!({"pid": 321, "sessionId": SESSION, "cwd": "/work/api"}).to_string(),
    )
    .unwrap();
    let transcript = env.client.transcript("t1", None, None).await.unwrap();
    assert_eq!(
        (transcript.agent.as_str(), transcript.items.len()),
        ("claude", 1)
    );
    let pi = env.dir.path().join("pi/sessions/--work-api--");
    fs::create_dir_all(&pi).unwrap();
    let message = json!({"type": "message", "id": "u1", "parentId": null,
        "message": {"role": "user", "content": [{"type": "text", "text": "hello pi"}]}});
    fs::write(
        pi.join("2026-12-06T10-00-00-000Z_abc.jsonl"),
        format!(
            "{}\n{message}\n",
            json!({"type": "session", "id": "abc", "cwd": "/work/api"})
        ),
    )
    .unwrap();
    let transcript = env.client.transcript("t3", None, None).await.unwrap();
    assert_eq!(
        (transcript.agent.as_str(), transcript.items.len()),
        ("pi", 1)
    );
    // opencode's database is not configured in this bridge.
    assert_eq!(
        problem(env.client.transcript("t2", None, None).await.unwrap_err()).0,
        404
    );
}

#[tokio::test]
async fn missed_events_resync_and_a_restarted_core_reconnects() {
    let mut env = start(setup).await;
    env.core().send_missed();
    env.core()
        .wait_until("a fresh subscription", |c| {
            c.calls("events.subscribe")
                .iter()
                .filter(|p| p.get("docs").is_none())
                .count()
                >= 2
        })
        .await;
    assert_eq!(env.client.agents().await.unwrap().agents.len(), 2);

    let path = env.core().path().to_owned();
    env.core = None;
    env.wait_connected(false).await;
    let info = env.client.info().await.unwrap();
    assert!(info.herdr.error.unwrap().contains("herdr-core"));

    let core = FakeCore::start(path);
    core.set_doc("herdr-app", layout());
    core.add_terminal(FakeTerminal::agent("t5", "sp2", "tb3", "pi", "idle"));
    env.core = Some(core);
    env.wait_connected(true).await;
    let agents: Vec<String> = env
        .client
        .agents()
        .await
        .unwrap()
        .agents
        .into_iter()
        .map(|a| a.pane_id)
        .collect();
    assert_eq!(agents, ["t5"]);
}

/// A line of a nanocode session log: `state` (the session's own) with records, inline.
fn nanocode_line(state: serde_json::Value, records: &[(&str, serde_json::Value)]) -> String {
    let mut header = json!({"type": "replace", "state_id": SESSION, "revision": 1,
                            "payload": state.to_string().len(), "records": []});
    let mut line = vec![state];
    for (key, content) in records {
        header["records"]
            .as_array_mut()
            .unwrap()
            .push(json!({"key": key, "value": content.to_string().len()}));
        line.push(content.clone());
    }
    line.insert(0, header);
    format!("{}\n", serde_json::Value::Array(line))
}

#[tokio::test]
async fn nanocode_is_an_agent_while_it_runs_and_its_log_tells_its_status() {
    let env = start(|core| {
        core.set_doc("herdr-app", layout());
        core.add_terminal(FakeTerminal::shell("t1", "sp1", "tb1"));
    })
    .await;
    assert!(env.agent("t1").await.is_none());

    // nanocode comes to the foreground: waiting for a first prompt.
    env.core()
        .set_foreground("t1", 777, &["/home/me/.nanocode/bin/nanocode"]);
    env.wait_agent("t1", "nanocode", AgentStatus::Idle).await;

    // A turn starts: the session its process owns says so.
    let sessions = env.dir.path().join("nanocode/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(sessions.join(format!("{SESSION}.owner")), "777\n").unwrap();
    let log = sessions.join(format!("{SESSION}.jsonl"));
    let prompt = json!({"role": "user", "content": [{"type": "text", "text": "fix the tests"}]});
    let reply = json!({"role": "assistant", "content": [{"type": "text", "text": "Fixed."}]});
    let messages = |items: &[&str]| json!({"messages": {"tail": {"levels": [], "items": items}}});
    let state = |operations, checkpoint| {
        json!({"nanocode_durable_state": {"operations": operations,
                                          "latest_checkpoint": checkpoint}})
    };
    let continuation = format!("={}", messages(&["b3:m0"]));
    fs::write(
        &log,
        nanocode_line(
            state(
                json!({"op": {"status": "pending", "continuation": continuation}}),
                json!(null),
            ),
            &[("b3:m0", prompt)],
        ),
    )
    .unwrap();
    env.wait_agent("t1", "nanocode", AgentStatus::Working).await;
    let transcript = env.client.transcript("t1", None, None).await.unwrap();
    assert_eq!(
        (transcript.agent.as_str(), transcript.session.as_str()),
        ("nanocode", SESSION)
    );
    assert!(matches!(
        &transcript.items[..],
        [TranscriptItem::User { text, .. }] if text == "fix the tests"
    ));

    // The turn ends.
    let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
    file.write_all(
        nanocode_line(
            state(json!({}), json!("b3:cp")),
            &[("b3:m1", reply), ("b3:cp", messages(&["b3:m0", "b3:m1"]))],
        )
        .as_bytes(),
    )
    .unwrap();
    drop(file);
    env.wait_agent("t1", "nanocode", AgentStatus::Done).await;
    let more = env
        .client
        .transcript("t1", Some(&transcript.cursor), None)
        .await
        .unwrap();
    assert!(matches!(
        &more.items[..],
        [TranscriptItem::Assistant { text, .. }] if text == "Fixed."
    ));

    // nanocode exits to the shell: no longer an agent.
    env.core().set_foreground("t1", 4242, &["zsh"]);
    for _ in 0..500 {
        if env.agent("t1").await.is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("t1 still listed: {:?}", env.agent("t1").await);
}

#[tokio::test]
async fn nanocode_starts_with_its_first_prompt_as_an_argument() {
    let env = start(|core| {
        setup(core);
        core.install_agent("nanocode", FakeAgent::Silent);
    })
    .await;
    let project = tempfile::tempdir().unwrap();
    let options = env.client.session_options().await.unwrap();
    assert!(options.agents.contains(&"nanocode".to_owned()));
    let started = env
        .client
        .start_session(&NewSession {
            agent: "nanocode".into(),
            cwd: project.path().to_string_lossy().into_owned(),
            workspace_id: Some("sp1".into()),
            prompt: Some("--help me; rm -rf /".into()),
            model: Some("claude-sonnet-5-5".into()),
            profile: None,
        })
        .await
        .unwrap();
    // nanocode reports no status to wait for: it was given the prompt as it started.
    assert!(started.ready && started.prompted);
    let run = &env.core().calls("terminal.run")[0];
    let argv: Vec<&str> = run["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let at = argv.iter().position(|a| *a == "nanocode").unwrap();
    assert_eq!(
        argv[at..],
        [
            "nanocode",
            "--model",
            "claude-sonnet-5-5",
            "--",
            "--help me; rm -rf /"
        ]
    );
    assert!(env.core().calls("terminal.send").is_empty());
}
