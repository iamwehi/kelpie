//! Starting agents from the app: fake herdr → bridge → HTTP → kelpie-core client.

use std::{sync::Arc, time::Duration};

use kelpie_bridge::{BridgeOptions, sessions::SessionPolicy};
use kelpie_core::{BridgeClient, ClientError, transport::UnixConnector};
use kelpie_herdr::{
    fake::{FakeAgent, FakeHerdr},
    launch::Timing,
};
use kelpie_proto::NewSession;
use tokio_util::sync::CancellationToken;

struct Env {
    _dir: tempfile::TempDir,
    project: tempfile::TempDir,
    herdr: FakeHerdr,
    client: BridgeClient,
    shutdown: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn start(policy: SessionPolicy) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    herdr.add_workspace("w1", "api");
    herdr.add_pane("w1:p1", "w1", Some("claude"), "idle");
    herdr.install_agent("claude", FakeAgent::Ready);
    herdr.install_agent("codex", FakeAgent::Blocked);
    let socket = dir.path().join("bridge.sock");
    let shutdown = CancellationToken::new();
    let timing = Timing {
        poll: Duration::from_millis(5),
        shell_start: Duration::from_millis(200),
        launch: Duration::from_millis(200),
        ready: Duration::from_secs(5),
    };
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "host-1".into(),
            host_label: "testbox".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            // What is installed where the tests run does not matter.
            sessions: policy
                .with_timing(timing)
                .with_installed(["claude", "codex"])
                .with_agent_settings(dir.path().join("home")),
            uploads: Default::default(),
            transcripts: Default::default(),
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
        _dir: dir,
        project: tempfile::tempdir().unwrap(),
        herdr,
        client,
        shutdown,
    }
}

fn session(env: &Env, agent: &str) -> NewSession {
    NewSession {
        agent: agent.into(),
        cwd: env.project.path().to_string_lossy().into_owned(),
        workspace_id: None,
        prompt: None,
        model: None,
        profile: None,
    }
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
async fn options_list_agents_directories_and_workspaces() {
    let env = start(SessionPolicy::default()).await;
    assert!(
        env.client
            .info()
            .await
            .unwrap()
            .capabilities
            .contains(&"sessions".to_owned())
    );
    let options = env.client.session_options().await.unwrap();
    // The installed agents, and a plain shell.
    assert_eq!(options.agents, ["claude", "codex", "shell"]);
    assert!(options.directories.contains(&options.home));
    assert_eq!(options.workspaces[0].workspace_id, "w1");
    assert_eq!(options.workspaces[0].label, "api");
    // Both take a model; Claude Code's aliases are suggested.
    assert_eq!(
        options.models.keys().collect::<Vec<_>>(),
        ["claude", "codex"]
    );
    assert_eq!(
        options.models["claude"],
        ["fable", "opus", "sonnet", "haiku"]
    );
}

#[tokio::test]
async fn an_agent_starts_with_the_model_asked_for() {
    let env = start(SessionPolicy::default()).await;
    let mut request = session(&env, "claude");
    request.model = Some("sonnet".into());
    env.client.start_session(&request).await.unwrap();
    let start = &env.herdr.requests("agent.start")[0];
    assert_eq!(start["args"], serde_json::json!(["--model", "sonnet"]));

    // herdr types it into a shell: nothing that would need quoting there.
    for bad in ["opus[1m]", "a; rm x", "-p"] {
        request.model = Some(bad.into());
        let (status, _) = problem(env.client.start_session(&request).await.unwrap_err());
        assert_eq!(status, 422, "{bad}");
    }
    // Hermes, with one of its profiles; only those it has.
    let hermes = env._dir.path().join("home/.hermes");
    std::fs::create_dir_all(hermes.join("profiles/work")).unwrap();
    env.herdr.install_agent("hermes", FakeAgent::Ready);
    let mut request = session(&env, "hermes");
    request.profile = Some("work".into());
    request.model = Some("anthropic/claude-opus-5.5".into());
    env.client.start_session(&request).await.unwrap();
    let start = &env.herdr.requests("agent.start")[1];
    assert_eq!(
        start["args"],
        serde_json::json!(["-p", "work", "--model", "anthropic/claude-opus-5.5"])
    );
    for (agent, profile) in [("hermes", "elsewhere"), ("claude", "work")] {
        let mut request = session(&env, agent);
        request.profile = Some(profile.into());
        let (status, _) = problem(env.client.start_session(&request).await.unwrap_err());
        assert_eq!(status, 422, "{agent} {profile}");
    }

    let mut shell = session(&env, "shell");
    shell.model = Some("sonnet".into());
    env.client.start_session(&shell).await.unwrap();
    assert_eq!(env.herdr.requests("agent.start").len(), 2);
}

#[tokio::test]
async fn ready_agent_gets_the_first_prompt_and_shows_up_in_the_inbox() {
    let env = start(SessionPolicy::default()).await;
    let mut request = session(&env, "claude");
    request.prompt = Some("fix the flaky test".into());
    let started = env.client.start_session(&request).await.unwrap();
    assert!(started.ready && started.prompted, "{started:?}");

    let create = &env.herdr.requests("workspace.create")[0];
    assert_eq!(create["cwd"], request.cwd);
    let label = env
        .project
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(create["label"], label);
    assert_eq!(
        env.herdr.requests("agent.prompt")[0]["text"],
        "fix the flaky test"
    );

    for _ in 0..200 {
        let agents = env.client.agents().await.unwrap().agents;
        if agents
            .iter()
            .any(|a| a.pane_id == started.pane_id && a.agent.as_deref() == Some("claude"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the new agent never reached the inbox");
}

#[tokio::test]
async fn tab_in_an_existing_workspace() {
    let env = start(SessionPolicy::default()).await;
    let mut request = session(&env, "claude");
    request.workspace_id = Some("w1".into());
    let started = env.client.start_session(&request).await.unwrap();
    assert_eq!(started.workspace_id, "w1");
    assert_eq!(env.herdr.requests("tab.create")[0]["label"], "claude");
    assert!(env.herdr.requests("workspace.create").is_empty());

    request.workspace_id = Some("w9".into());
    assert_eq!(
        problem(env.client.start_session(&request).await.unwrap_err()).0,
        404
    );
}

#[tokio::test]
async fn blocked_agent_is_started_without_the_prompt() {
    let env = start(SessionPolicy::default()).await;
    let mut request = session(&env, "codex");
    request.prompt = Some("hello".into());
    let started = env.client.start_session(&request).await.unwrap();
    assert!(!started.ready && !started.prompted, "{started:?}");
    assert!(env.herdr.requests("agent.prompt").is_empty());
}

#[tokio::test]
async fn missing_agent_is_reported_and_its_workspace_removed() {
    let env = start(SessionPolicy::default()).await;
    let (status, detail) = problem(
        env.client
            .start_session(&session(&env, "amp"))
            .await
            .unwrap_err(),
    );
    assert_eq!(status, 422);
    assert!(detail.contains("installed"), "{detail}");
    let created = &env.herdr.requests("workspace.create");
    assert_eq!(created.len(), 1);
    assert_eq!(env.herdr.requests("workspace.close").len(), 1);
}

#[tokio::test]
async fn invalid_requests_are_refused_before_herdr_sees_them() {
    let env = start(SessionPolicy::default()).await;
    let mut bash = session(&env, "bash");
    assert_eq!(
        problem(env.client.start_session(&bash).await.unwrap_err()).0,
        422
    );
    bash.agent = "claude".into();
    for cwd in ["relative/dir", "/definitely/not/here"] {
        bash.cwd = cwd.into();
        assert_eq!(
            problem(env.client.start_session(&bash).await.unwrap_err()).0,
            422
        );
    }
    let mut long = session(&env, "claude");
    long.prompt = Some("x".repeat(kelpie_proto::MAX_INPUT_TEXT + 1));
    assert_eq!(
        problem(env.client.start_session(&long).await.unwrap_err()).0,
        413
    );
    assert!(env.herdr.requests("workspace.create").is_empty());
}

#[tokio::test]
async fn sessions_can_be_turned_off() {
    let env = start(SessionPolicy::disabled()).await;
    assert!(
        !env.client
            .info()
            .await
            .unwrap()
            .capabilities
            .contains(&"sessions".to_owned())
    );
    assert_eq!(
        problem(env.client.session_options().await.unwrap_err()).0,
        403
    );
    let (status, _) = problem(
        env.client
            .start_session(&session(&env, "claude"))
            .await
            .unwrap_err(),
    );
    assert_eq!(status, 403);
}

async fn wait_until_gone(env: &Env, pane_id: &str) {
    for _ in 0..200 {
        let agents = env.client.agents().await.unwrap().agents;
        if !agents.iter().any(|a| a.pane_id == pane_id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{pane_id} stayed in the inbox after closing");
}

#[tokio::test]
async fn closing_an_agent_removes_only_what_it_occupied() {
    let env = start(SessionPolicy::default()).await;
    assert!(
        env.client
            .info()
            .await
            .unwrap()
            .capabilities
            .contains(&"close".to_owned())
    );
    // A shell next to the agent in w1's first tab.
    env.herdr.add_pane("w1:p2", "w1", None, "unknown");

    // A tab of its own in w1: the tab goes, the workspace stays.
    let mut request = session(&env, "claude");
    request.workspace_id = Some("w1".into());
    let in_tab = env.client.start_session(&request).await.unwrap();
    env.client.close(&in_tab.pane_id).await.unwrap();
    assert_eq!(env.herdr.requests("tab.close").len(), 1);
    assert!(env.herdr.requests("workspace.close").is_empty());
    wait_until_gone(&env, &in_tab.pane_id).await;

    // A workspace of its own: the workspace goes.
    let alone = env
        .client
        .start_session(&session(&env, "claude"))
        .await
        .unwrap();
    env.client.close(&alone.pane_id).await.unwrap();
    assert_eq!(
        env.herdr.requests("workspace.close")[0]["workspace_id"],
        alone.workspace_id
    );
    wait_until_gone(&env, &alone.pane_id).await;

    // Sharing a tab with the shell: only its pane goes.
    env.client.close("w1:p1").await.unwrap();
    assert_eq!(env.herdr.requests("pane.close")[0]["pane_id"], "w1:p1");
    assert_eq!(env.herdr.requests("tab.close").len(), 1);
    wait_until_gone(&env, "w1:p1").await;
}

#[tokio::test]
async fn only_agents_can_be_closed() {
    let env = start(SessionPolicy::default()).await;
    env.herdr.add_pane("w1:p2", "w1", None, "unknown");
    assert_eq!(problem(env.client.close("w1:p2").await.unwrap_err()).0, 403);
    assert_eq!(problem(env.client.close("w1:p9").await.unwrap_err()).0, 404);
    for method in ["pane.close", "tab.close", "workspace.close"] {
        assert!(env.herdr.requests(method).is_empty(), "{method}");
    }
}

#[tokio::test]
async fn a_plain_shell_lists_until_it_is_closed() {
    let env = start(SessionPolicy::default()).await;
    let mut request = session(&env, "shell");
    // A shell takes no first prompt.
    request.prompt = Some("ls".into());
    let started = env.client.start_session(&request).await.unwrap();
    assert!(started.ready && !started.prompted, "{started:?}");
    assert_eq!(env.herdr.requests("workspace.create").len(), 1);
    for method in ["agent.start", "agent.prompt", "pane.send_input"] {
        assert!(env.herdr.requests(method).is_empty(), "{method}");
    }

    let mut listed = None;
    for _ in 0..200 {
        let agents = env.client.agents().await.unwrap().agents;
        listed = agents.into_iter().find(|a| a.pane_id == started.pane_id);
        if listed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(listed.expect("listed").agent.as_deref(), Some("shell"));

    // Closed like an agent, while the user's own shells stay refused.
    env.herdr.add_pane("w1:p2", "w1", None, "unknown");
    assert_eq!(problem(env.client.close("w1:p2").await.unwrap_err()).0, 403);
    env.client.close(&started.pane_id).await.unwrap();
    assert_eq!(
        env.herdr.requests("workspace.close")[0]["workspace_id"],
        started.workspace_id
    );
    wait_until_gone(&env, &started.pane_id).await;
}

#[tokio::test]
async fn a_shell_only_when_the_config_lists_it() {
    let config = kelpie_bridge::config::SessionsConfig {
        enabled: true,
        agents: Some(vec!["claude".into()]),
    };
    let env = start(SessionPolicy::from_config(&config)).await;
    assert_eq!(
        env.client.session_options().await.unwrap().agents,
        ["claude"]
    );
    assert_eq!(
        problem(
            env.client
                .start_session(&session(&env, "shell"))
                .await
                .unwrap_err()
        ),
        (
            422,
            "this host does not allow starting \"shell\"".to_owned()
        )
    );
}

#[tokio::test]
async fn shells_are_still_listed_after_a_restart() {
    let state = tempfile::tempdir().unwrap();
    let file = state.path().join("shells.json");
    let env = start(SessionPolicy::default().with_shells_file(file.clone())).await;
    let started = env
        .client
        .start_session(&session(&env, "shell"))
        .await
        .unwrap();
    let listed = |client: BridgeClient, pane: String| async move {
        for _ in 0..200 {
            let agents = client.agents().await.unwrap().agents;
            if let Some(agent) = agents.into_iter().find(|a| a.pane_id == pane) {
                return agent.agent;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        None
    };
    assert_eq!(
        listed(env.client.clone(), started.pane_id.clone())
            .await
            .as_deref(),
        Some("shell")
    );

    // Another bridge on the same herdr and file: the shell is still one, and still closes.
    env.shutdown.cancel();
    let socket = env._dir.path().join("bridge-2.sock");
    let shutdown = CancellationToken::new();
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "host-1".into(),
            host_label: "testbox".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(env.herdr.path().to_owned()),
            api_socket: socket.clone(),
            event_buffer: 64,
            sessions: SessionPolicy::default().with_shells_file(file),
            uploads: Default::default(),
            transcripts: Default::default(),
            terminal: Default::default(),
            revoked_file: None,
            push: Default::default(),
        },
        shutdown.clone(),
    ));
    let client = BridgeClient::new(Arc::new(UnixConnector::new(socket)), "test-device");
    for _ in 0..200 {
        if client.info().await.is_ok_and(|i| i.herdr.connected) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        listed(client.clone(), started.pane_id.clone())
            .await
            .as_deref(),
        Some("shell")
    );
    client.close(&started.pane_id).await.unwrap();
    shutdown.cancel();
}
