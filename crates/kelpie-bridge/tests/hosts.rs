//! kelpie-core's `HostManager` against two real bridges (each on a fake herdr): the merged inbox,
//! live updates, per-host state and host removal.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use kelpie_bridge::BridgeOptions;
use kelpie_core::{
    hosts::{HostAgent, HostConfig, HostManager, HostState, HostStatus, Listener, Transport},
    ssh::ClientKey,
};
use kelpie_herdr::fake::FakeHerdr;
use kelpie_proto::{AgentStatus, PaneInput};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Recorder {
    hosts: Mutex<Vec<HostState>>,
    agents: Mutex<Vec<HostAgent>>,
    changed: Notify,
}

impl Listener for Recorder {
    fn hosts_changed(&self, hosts: Vec<HostState>) {
        *self.hosts.lock().unwrap() = hosts;
        self.changed.notify_waiters();
    }
    fn agents_changed(&self, agents: Vec<HostAgent>) {
        *self.agents.lock().unwrap() = agents;
        self.changed.notify_waiters();
    }
}

impl Recorder {
    async fn wait(&self, what: &str, pred: impl Fn(&[HostState], &[HostAgent]) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let notified = self.changed.notified();
            if pred(&self.hosts.lock().unwrap(), &self.agents.lock().unwrap()) {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                panic!(
                    "timed out waiting for {what}: hosts {:?}, agents {:?}",
                    self.hosts.lock().unwrap(),
                    self.agents.lock().unwrap()
                );
            }
        }
    }

    fn panes(&self) -> Vec<(String, String, AgentStatus)> {
        self.agents
            .lock()
            .unwrap()
            .iter()
            .map(|a| (a.host_id.clone(), a.agent.pane_id.clone(), a.agent.status))
            .collect()
    }
}

struct Bridge {
    _dir: tempfile::TempDir,
    herdr: FakeHerdr,
    socket: PathBuf,
    shutdown: CancellationToken,
}

impl Bridge {
    async fn start(id: &str, setup: impl FnOnce(&FakeHerdr)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
        setup(&herdr);
        let socket = dir.path().join("bridge.sock");
        let shutdown = CancellationToken::new();
        tokio::spawn(kelpie_bridge::run(
            BridgeOptions {
                host_id: id.into(),
                host_label: format!("{id}-label"),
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
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Self {
            _dir: dir,
            herdr,
            socket,
            shutdown,
        }
    }

    fn config(&self, id: &str) -> HostConfig {
        HostConfig {
            id: id.into(),
            label: id.to_uppercase(),
            transport: Transport::Local(self.socket.clone()),
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn manager(recorder: &Arc<Recorder>) -> HostManager {
    HostManager::new(
        ClientKey::generate("test").unwrap(),
        "test-device",
        recorder.clone(),
        tokio::runtime::Handle::current(),
    )
}

#[tokio::test]
async fn merges_hosts_into_one_inbox_most_urgent_first() {
    let a = Bridge::start("a", |h| {
        h.add_workspace("w1", "api");
        h.add_pane("w1:p1", "w1", Some("claude"), "working");
    })
    .await;
    let b = Bridge::start("b", |h| {
        h.add_workspace("w1", "web");
        h.add_pane("w1:p1", "w1", Some("codex"), "blocked");
        h.add_pane("w1:p2", "w1", Some("claude"), "idle");
    })
    .await;
    let recorder = Arc::new(Recorder::default());
    let manager = manager(&recorder);
    manager
        .set_hosts(vec![a.config("a"), b.config("b")])
        .unwrap();
    manager.start();

    recorder
        .wait("both hosts connected", |hosts, agents| {
            hosts
                .iter()
                .all(|h| h.status == HostStatus::Connected && h.herdr_connected && h.sessions)
                && agents.len() == 3
        })
        .await;
    assert_eq!(
        recorder.panes(),
        [
            ("b".into(), "w1:p1".into(), AgentStatus::Blocked),
            ("a".into(), "w1:p1".into(), AgentStatus::Working),
            ("b".into(), "w1:p2".into(), AgentStatus::Idle),
        ]
    );
    assert!(
        recorder
            .hosts
            .lock()
            .unwrap()
            .iter()
            .all(|h| h.herdr_connected && h.sessions)
    );
    assert_eq!(recorder.hosts.lock().unwrap()[0].post_quantum, None);

    // A live change on host a reorders the inbox.
    a.herdr.set_status("w1:p1", "blocked");
    recorder
        .wait("a's agent blocked", |_, agents| {
            agents
                .iter()
                .filter(|x| x.agent.status == AgentStatus::Blocked)
                .count()
                == 2
        })
        .await;

    // Input goes to the right host.
    let reply = PaneInput {
        text: Some("y".into()),
        keys: vec!["enter".into()],
    };
    manager.input("b", "w1:p1", &reply).await.unwrap();
    assert_eq!(b.herdr.requests("pane.send_input").len(), 1);
    assert!(a.herdr.requests("pane.send_input").is_empty());
    assert!(manager.input("zzz", "w1:p1", &reply).await.is_err());

    // Removing a host drops its agents.
    manager.set_hosts(vec![a.config("a")]).unwrap();
    recorder
        .wait("only host a left", |hosts, agents| {
            hosts.len() == 1 && agents.iter().all(|x| x.host_id == "a")
        })
        .await;

    manager.stop();
    recorder
        .wait("stopped", |hosts, _| {
            hosts.iter().all(|h| h.status == HostStatus::Disconnected)
        })
        .await;
}

#[tokio::test]
async fn refuses_a_different_bridge_and_recovers_when_a_bridge_returns() {
    let a = Bridge::start("a", |h| h.add_workspace("w1", "api")).await;
    let recorder = Arc::new(Recorder::default());
    let manager = manager(&recorder);

    // Paired with "x", but the bridge at that socket is "a".
    manager.set_hosts(vec![a.config("x")]).unwrap();
    manager.start();
    recorder
        .wait("wrong bridge refused", |hosts, _| {
            matches!(&hosts[0].status, HostStatus::Error(e) if e.contains("different bridge"))
        })
        .await;

    // A host whose bridge is not running yet errors, then connects once it starts.
    let dir = tempfile::tempdir().unwrap();
    let later = dir.path().join("later.sock");
    manager
        .set_hosts(vec![HostConfig {
            id: "later".into(),
            label: "LATER".into(),
            transport: Transport::Local(later.clone()),
        }])
        .unwrap();
    recorder
        .wait("not running yet", |hosts, _| {
            matches!(hosts[0].status, HostStatus::Error(_))
        })
        .await;
    let herdr = FakeHerdr::start(dir.path().join("herdr.sock"));
    let shutdown = CancellationToken::new();
    tokio::spawn(kelpie_bridge::run(
        BridgeOptions {
            host_id: "later".into(),
            host_label: "later".into(),
            backend: kelpie_bridge::backend::BackendTarget::Herdr(herdr.path().to_owned()),
            api_socket: later,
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
    manager.refresh();
    recorder
        .wait("connected after start", |hosts, _| {
            hosts[0].status == HostStatus::Connected
        })
        .await;
    shutdown.cancel();
}
