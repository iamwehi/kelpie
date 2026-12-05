//! `kelpie-cli`: desktop test client for Kelpie bridges.

use std::{path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

use clap::{Parser, Subcommand};
use kelpie_core::{
    BridgeClient, ClientError,
    ssh::{ClientKey, Hop, HopSpec, SshConnector, SshTarget},
    transport::{Connector, UnixConnector},
};
use kelpie_proto::{Agent, Event};

/// Kelpie desktop test client.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Device id sent to the bridge.
    #[arg(long, default_value = "kelpie-cli", global = true)]
    device_id: String,
    #[command(subcommand)]
    target: Target,
}

#[derive(Debug, Subcommand)]
enum Target {
    /// Talk to the bridge on this machine through its unix socket.
    Local {
        /// Bridge socket (default: the bridge's default path).
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        command: Command,
    },
    /// Talk to a bridge over SSH, optionally through jump hosts.
    ///
    /// Host keys are pinned: give each one's fingerprint after `=`. To look one up:
    /// `ssh-keyscan -t ed25519 HOST | ssh-keygen -lf -`.
    Ssh {
        /// Device private key (create one with `kelpie-cli keygen`).
        #[arg(long)]
        key: PathBuf,
        /// Jump host, `[user@]host[:port]=SHA256:…`; repeat for a chain, in connection order.
        #[arg(long = "via", value_name = "HOP")]
        jumps: Vec<String>,
        /// Offer only post-quantum key exchange (mlkem768x25519-sha256) on every hop.
        #[arg(long)]
        require_pq: bool,
        /// Absolute path of the bridge socket on the destination.
        #[arg(long)]
        socket: String,
        /// Destination, `[user@]host[:port]=SHA256:…`.
        destination: String,
        #[command(subcommand)]
        command: Command,
    },
    /// Create a device key for `ssh`; prints the public key to authorize on each host.
    Keygen {
        /// Where to write the private key (must not exist).
        path: PathBuf,
        /// Key comment.
        #[arg(long, default_value = "kelpie-cli")]
        comment: String,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Bridge and herdr information.
    Info,
    /// List agents.
    Agents,
    /// Print the agent list, then every change as it happens.
    Watch,
    /// Attach this terminal to a pane's live terminal. Ctrl+] detaches.
    Attach {
        /// Pane id, as `agents` lists it.
        pane: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let result = runtime.block_on(run(cli));
    // `attach` may leave a blocking read of stdin behind; don't wait for a keypress.
    runtime.shutdown_timeout(Duration::from_millis(100));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kelpie-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let (connector, command): (Arc<dyn Connector>, Command) = match cli.target {
        Target::Local { socket, command } => {
            let socket = match socket {
                Some(socket) => socket,
                None => default_socket()?,
            };
            (Arc::new(UnixConnector::new(socket)), command)
        }
        Target::Ssh {
            key,
            jumps,
            require_pq,
            socket,
            destination,
            command,
        } => {
            let key = ClientKey::from_openssh(&std::fs::read_to_string(&key)?)?;
            let hops = jumps
                .iter()
                .chain(std::iter::once(&destination))
                .map(|spec| parse_hop(spec, require_pq))
                .collect::<Result<_, _>>()?;
            let connector = SshConnector::new(SshTarget { hops, socket }, key)?;
            for hop in connector.security().await? {
                let pq = if hop.post_quantum() {
                    "post-quantum"
                } else {
                    "NOT post-quantum"
                };
                eprintln!("{}: {} ({pq})", hop.hop, hop.kex);
            }
            (Arc::new(connector), command)
        }
        Target::Keygen { path, comment } => return keygen(&path, &comment),
    };
    let client = BridgeClient::new(connector, cli.device_id);
    match command {
        Command::Info => println!("{}", serde_json::to_string_pretty(&client.info().await?)?),
        Command::Agents => print_agents(&client.agents().await?.agents),
        Command::Watch => watch(&client).await,
        Command::Attach { pane } => attach(&client, &pane).await?,
    }
    Ok(())
}

/// Ctrl+]: detach, as in telnet.
const DETACH: u8 = 0x1d;

/// Puts the local terminal in raw mode until dropped.
struct RawMode(rustix::termios::Termios);

impl RawMode {
    fn enable() -> std::io::Result<Self> {
        let stdin = rustix::stdio::stdin();
        let saved = rustix::termios::tcgetattr(stdin)?;
        let mut raw = saved.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(stdin, rustix::termios::OptionalActions::Flush, &raw)?;
        Ok(Self(saved))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = rustix::termios::tcsetattr(
            rustix::stdio::stdin(),
            rustix::termios::OptionalActions::Flush,
            &self.0,
        );
    }
}

fn local_size() -> (u16, u16) {
    match rustix::termios::tcgetwinsize(rustix::stdio::stdout()) {
        Ok(size) if size.ws_col > 0 && size.ws_row > 0 => (size.ws_col, size.ws_row),
        _ => (80, 24),
    }
}

async fn attach(client: &BridgeClient, pane: &str) -> Result<(), Box<dyn std::error::Error>> {
    use kelpie_core::terminal::TerminalEvent;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        signal::unix::{SignalKind, signal},
    };

    let (cols, rows) = local_size();
    let (mut input, mut output) = client.terminal(pane, cols, rows).await?.split();
    eprintln!("kelpie-cli: attached to {pane}; Ctrl+] detaches\r");
    let raw = RawMode::enable()?;
    let mut resized = signal(SignalKind::window_change())?;

    let typing = async {
        let mut stdin = tokio::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            tokio::select! {
                read = stdin.read(&mut buf) => {
                    let n = read?;
                    if n == 0 {
                        return Ok::<_, Box<dyn std::error::Error>>(());
                    }
                    let typed = &buf[..n];
                    if let Some(at) = typed.iter().position(|&b| b == DETACH) {
                        if at > 0 {
                            input.write(typed[..at].to_vec()).await?;
                        }
                        return Ok(());
                    }
                    input.write(typed.to_vec()).await?;
                }
                Some(()) = resized.recv() => {
                    let (cols, rows) = local_size();
                    input.resize(cols, rows).await?;
                }
            }
        }
    };
    let printing = async {
        let mut stdout = tokio::io::stdout();
        while let Some(event) = output.next().await? {
            match event {
                TerminalEvent::Output(data) => {
                    stdout.write_all(&data).await?;
                    stdout.flush().await?;
                }
                TerminalEvent::Exit { code } => return Ok::<_, Box<dyn std::error::Error>>(code),
            }
        }
        Ok(None)
    };
    let ended = tokio::select! {
        typed = typing => typed.map(|()| None),
        printed = printing => printed.map(Some),
    };
    drop(raw);
    match ended? {
        None => eprintln!("\nkelpie-cli: detached"),
        Some(Some(code)) => eprintln!("\nkelpie-cli: the terminal ended (exit {code})"),
        Some(None) => eprintln!("\nkelpie-cli: the terminal ended"),
    }
    Ok(())
}

fn keygen(path: &std::path::Path, comment: &str) -> Result<(), Box<dyn std::error::Error>> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let key = ClientKey::generate(comment)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(key.to_openssh().as_bytes())?;
    println!("{}", key.public_openssh());
    eprintln!("wrote {} ({})", path.display(), key.fingerprint());
    Ok(())
}

/// A hop for `ssh`: the fingerprint is required, the user defaults to `$USER`.
fn parse_hop(spec: &str, require_pq: bool) -> Result<Hop, String> {
    let hop = HopSpec::parse(spec)?;
    let host_key = hop
        .host_key
        .ok_or_else(|| format!("{spec:?} needs its host key: append =SHA256:…"))?;
    let user = match hop.user {
        Some(user) => user,
        None => std::env::var("USER").map_err(|_| format!("{spec:?}: give user@host"))?,
    };
    Ok(Hop {
        host: hop.host,
        port: hop.port,
        user,
        host_key,
        require_pq,
    })
}

/// Mirrors `kelpie-bridge`'s default: `$XDG_RUNTIME_DIR/kelpie/bridge.sock`, else `~/.kelpie/bridge.sock`.
fn default_socket() -> Result<PathBuf, &'static str> {
    if let Some(runtime) = dirs::runtime_dir() {
        return Ok(runtime.join("kelpie").join("bridge.sock"));
    }
    Ok(dirs::home_dir()
        .ok_or("cannot determine home directory")?
        .join(".kelpie")
        .join("bridge.sock"))
}

fn print_agents(agents: &[Agent]) {
    if agents.is_empty() {
        println!("(no agents)");
    }
    for agent in agents {
        println!("{}", describe(agent));
    }
}

fn describe(a: &Agent) -> String {
    let status = serde_json::to_value(a.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let name = a
        .pane_name
        .as_deref()
        .map(|n| format!(" \"{n}\""))
        .unwrap_or_default();
    format!(
        "{status:<8} {:<10} {:<12} {}/{}{name}",
        a.pane_id,
        a.agent.as_deref().unwrap_or("-"),
        a.workspace_name,
        a.tab_name
    )
}

/// UTC wall-clock time as `HH:MM:SS`.
fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    )
}

async fn watch(client: &BridgeClient) {
    let mut delay = Duration::from_millis(500);
    loop {
        match watch_once(client).await {
            Ok(()) => delay = Duration::from_millis(500),
            Err(e) => {
                eprintln!("{} connection problem: {e}; retrying in {delay:?}", clock());
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(10));
            }
        }
    }
}

/// One list + stream cycle; returns `Ok` when the bridge asks for a resync or ends the stream.
async fn watch_once(client: &BridgeClient) -> Result<(), ClientError> {
    let list = client.agents().await?;
    println!("{} --- {} agent(s) ---", clock(), list.agents.len());
    print_agents(&list.agents);
    let mut events = client.events(Some(&list.cursor)).await?;
    while let Some(received) = events.next().await? {
        match received.event {
            Event::Agent(agent) => println!("{} {}", clock(), describe(&agent)),
            Event::AgentRemoved(r) => println!("{} removed  {}", clock(), r.pane_id),
            Event::Herdr(h) if h.connected => {
                println!(
                    "{} herdr connected ({})",
                    clock(),
                    h.version.as_deref().unwrap_or("?")
                );
            }
            Event::Herdr(h) => println!(
                "{} herdr disconnected: {}",
                clock(),
                h.error.as_deref().unwrap_or("?")
            ),
            Event::Resync => {
                println!("{} resync", clock());
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hops_need_a_pinned_key() {
        let hop = parse_hop("ann@box.lan:2222=SHA256:abc", true).unwrap();
        assert_eq!((hop.user.as_str(), hop.port), ("ann", 2222));
        assert!(hop.require_pq);
        assert!(parse_hop("ann@box.lan", false).is_err());
    }

    fn agent(status: kelpie_proto::AgentStatus) -> Agent {
        Agent {
            pane_id: "p1".into(),
            terminal_id: "t".into(),
            workspace_id: "w".into(),
            workspace_name: "api".into(),
            tab_id: "t1".into(),
            tab_name: "main".into(),
            pane_name: None,
            agent: Some("claude".into()),
            status,
            status_since_ms: 1,
        }
    }

    #[test]
    fn describe_aligns_status_and_quotes_a_pane() {
        let line = describe(&agent(kelpie_proto::AgentStatus::Blocked));
        assert_eq!(&line[..8], "blocked ");
        let mut named = agent(kelpie_proto::AgentStatus::Idle);
        named.pane_name = Some("shell".into());
        named.agent = None;
        let line = describe(&named);
        assert!(line.contains("\"shell\""));
        assert!(line.contains('-'));
    }

    #[test]
    fn hop_without_user_uses_env_user() {
        let Ok(user) = std::env::var("USER") else {
            return;
        };
        let hop = parse_hop("box.lan=SHA256:abc", true).unwrap();
        assert_eq!(hop.user, user);
        assert!(hop.require_pq);
        let hop = parse_hop("box.lan=SHA256:abc", false).unwrap();
        assert_eq!(hop.user, user);
        assert!(!hop.require_pq);
    }

    #[test]
    fn clock_is_hours_minutes_seconds() {
        let text = clock();
        let bytes = text.as_bytes();
        assert_eq!(bytes.len(), 8);
        assert_eq!(bytes[2], b':');
        assert_eq!(bytes[5], b':');
        assert!(
            bytes
                .iter()
                .enumerate()
                .all(|(i, b)| { i == 2 || i == 5 || b.is_ascii_digit() })
        );
    }
}
