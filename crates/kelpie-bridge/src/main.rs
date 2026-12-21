//! `kelpie-bridge`: per-machine daemon exposing herdr agents to the Kelpie app.

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use kelpie_bridge::{
    BridgeOptions, config,
    devices::{self, Authorized},
    doctor,
    pair::{self, PairError, PairOptions},
    push, revocation,
};
use kelpie_core::ssh::{DevicePublicKey, HopSpec};
use tokio_util::sync::CancellationToken;

/// Kelpie bridge daemon.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Configuration file (default: platform config directory).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create the configuration (host id and label).
    Init {
        /// Machine name shown in the app (default: hostname).
        #[arg(long)]
        label: Option<String>,
        /// Replace an existing configuration (generates a new host id).
        #[arg(long)]
        force: bool,
    },
    /// Run the bridge in the foreground.
    Run,
    /// Pair a phone: print a QR code for the app, then authorize the key the app shows.
    Pair {
        /// Name or address the phone uses to reach this machine (default: this machine's name).
        #[arg(long)]
        host: Option<String>,
        /// This machine's SSH port.
        #[arg(long, default_value_t = 22)]
        port: u16,
        /// Login user (default: the current user).
        #[arg(long)]
        user: Option<String>,
        /// Jump host the phone connects through, `[user@]host[:port][=SHA256:…]`; repeat for a
        /// chain, in connection order.
        #[arg(long = "via", value_name = "HOP")]
        jumps: Vec<String>,
        /// File to add the phone's key to (default: ~/.ssh/authorized_keys).
        #[arg(long)]
        authorized_keys: Option<PathBuf>,
    },
    /// Check what the app needs on this machine (herdr, the bridge, sshd, keys) and explain
    /// each problem.
    Doctor {
        /// sshd's port (default: from sshd_config, else 22).
        #[arg(long)]
        port: Option<u16>,
        /// The file sshd reads device keys from (default: ~/.ssh/authorized_keys).
        #[arg(long)]
        authorized_keys: Option<PathBuf>,
        /// sshd's configuration.
        #[arg(long, default_value = "/etc/ssh/sshd_config")]
        sshd_config: PathBuf,
    },
    /// Serve the bridge's agents as MCP tools on stdin and stdout, for an agent that watches the
    /// others (read-only). The bridge must be running.
    Mcp,
    /// Manage paired devices.
    Devices {
        #[command(subcommand)]
        command: DevicesCommand,
    },
}

#[derive(Debug, Subcommand)]
enum DevicesCommand {
    /// Show the paired devices, and whether each gets notifications.
    List {
        /// File the keys are in (default: ~/.ssh/authorized_keys).
        #[arg(long)]
        authorized_keys: Option<PathBuf>,
    },
    /// Remove a device (a lost phone): its key, its notifications, its open connections.
    Revoke {
        /// Its name, fingerprint (`SHA256:…`) or device id, as `devices list` shows them.
        device: String,
        /// File the keys are in (default: ~/.ssh/authorized_keys).
        #[arg(long)]
        authorized_keys: Option<PathBuf>,
    },
    /// Allow a device key to reach the bridge (forwarding only: no shell, no commands).
    Authorize {
        /// The key as the app shows it: `ssh-ed25519 AAAA… name`.
        #[arg(required = true, num_args = 1..)]
        key: Vec<String>,
        /// File to add the key to (default: ~/.ssh/authorized_keys).
        #[arg(long)]
        authorized_keys: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging();
    match real_main(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kelpie-bridge: {e}");
            ExitCode::FAILURE
        }
    }
}

fn real_main(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let config_path = match cli.config {
        Some(path) => path,
        None => config::default_config_path()?,
    };
    match cli.command {
        Command::Init { label, force } => {
            let label = label.unwrap_or_else(hostname);
            let config = config::Config::generate(label);
            config.write(&config_path, force)?;
            println!(
                "wrote {} (host id {})",
                config_path.display(),
                config.host_id
            );
            Ok(())
        }
        Command::Run => {
            let options =
                BridgeOptions::from_config(&config::Config::load(&config_path)?, &config_path)?;
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(async {
                let shutdown = CancellationToken::new();
                tokio::spawn(cancel_on_signal(shutdown.clone()));
                kelpie_bridge::run(options, shutdown).await
            })?;
            Ok(())
        }
        Command::Pair {
            host,
            port,
            user,
            jumps,
            authorized_keys,
        } => {
            let config = config::Config::load(&config_path)?;
            let options = PairOptions {
                host_id: config.host_id.clone(),
                label: config.host_label.clone(),
                socket: config.socket_path()?,
                host: host.unwrap_or_else(full_hostname),
                port,
                user: user.map_or_else(current_user, Ok)?,
                jumps: jumps
                    .iter()
                    .map(|j| HopSpec::parse(j))
                    .collect::<Result<_, _>>()?,
            };
            let authorized_keys = authorized_keys_path(authorized_keys)?;
            run_pair(&options, &authorized_keys, &config_path)
        }
        Command::Doctor {
            port,
            authorized_keys,
            sshd_config,
        } => {
            let options = doctor::DoctorOptions {
                config_path,
                authorized_keys: authorized_keys_path(authorized_keys)?,
                ssh_port: port,
                sshd_config,
                user: current_user()?,
                home: dirs::home_dir().ok_or("cannot determine the home directory")?,
            };
            let findings = tokio::runtime::Runtime::new()?.block_on(doctor::run(&options));
            for finding in &findings {
                println!("{finding}");
            }
            let problems = findings
                .iter()
                .filter(|f| f.level == doctor::Level::Fail)
                .count();
            match problems {
                0 => Ok(()),
                n => Err(format!("{n} problem(s) to fix").into()),
            }
        }
        Command::Mcp => {
            let socket = config::Config::load(&config_path)?.socket_path()?;
            let client = kelpie_core::BridgeClient::new(
                std::sync::Arc::new(kelpie_core::transport::UnixConnector::new(socket)),
                kelpie_bridge::mcp::DEVICE_ID,
            );
            tokio::runtime::Runtime::new()?.block_on(kelpie_bridge::mcp::serve(
                client,
                tokio::io::BufReader::new(tokio::io::stdin()),
                tokio::io::stdout(),
            ))?;
            Ok(())
        }
        Command::Devices { command } => match command {
            DevicesCommand::Authorize {
                key,
                authorized_keys,
            } => {
                let key = DevicePublicKey::parse(&key.join(" "))?;
                let path = authorized_keys_path(authorized_keys)?;
                authorize(&path, &key, &config_path)
            }
            DevicesCommand::List { authorized_keys } => {
                list_devices(&authorized_keys_path(authorized_keys)?, &config_path)
            }
            DevicesCommand::Revoke {
                device,
                authorized_keys,
            } => revoke_device(
                &authorized_keys_path(authorized_keys)?,
                &config_path,
                &device,
            ),
        },
    }
}

/// Authorizes `key` and lifts an earlier revocation of it.
fn authorize(
    path: &std::path::Path,
    key: &DevicePublicKey,
    config_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    report_authorized(path, key, devices::authorize(path, key)?);
    if revocation::lift(&config::Config::revoked_path(config_path), &key.fingerprint)? {
        println!("It had been revoked; the bridge accepts it again.");
    }
    Ok(())
}

fn list_devices(
    path: &std::path::Path,
    config_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let paired = devices::list(path)?;
    let notified = push::registered_devices(&config::Config::push_state_path(config_path))?;
    let revoked = revocation::load(&config::Config::revoked_path(config_path))?;
    if paired.is_empty() {
        println!(
            "No paired devices in {}. Pair one with: kelpie-bridge pair",
            path.display()
        );
    } else {
        println!("Paired devices ({}):", path.display());
        let width = paired.iter().map(|d| d.name.len()).max().unwrap_or(0);
        for device in &paired {
            let push = if notified.contains_key(&device.device_id) {
                "notifications on"
            } else {
                "no notifications"
            };
            println!("  {:width$}  {}  {push}", device.name, device.fingerprint);
        }
    }
    if !revoked.is_empty() {
        println!("Revoked (refused if they connect):");
        for device in revoked.values() {
            println!("  {}  {}", device.name, device.fingerprint);
        }
    }
    Ok(())
}

fn revoke_device(
    path: &std::path::Path,
    config_path: &std::path::Path,
    query: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let paired = devices::list(path)?;
    let device = devices::find(&paired, query)?;
    // Recorded first: a running bridge refuses the device even if removing the key fails.
    revocation::add(&config::Config::revoked_path(config_path), device)?;
    let removed = devices::remove(path, &device.fingerprint)?;
    println!("Revoked {} ({}):", device.name, device.fingerprint);
    println!(
        "  - removed its key from {} ({removed} line{})",
        path.display(),
        if removed == 1 { "" } else { "s" }
    );
    println!(
        "  - a running bridge stops its notifications, closes its connections and refuses its \
         requests within a few seconds"
    );
    println!(
        "If it connected through jump hosts, also remove the line ending in \
         \"{}{}\" from their ~/.ssh/authorized_keys.",
        devices::COMMENT_PREFIX,
        device.name
    );
    Ok(())
}

fn run_pair(
    options: &PairOptions,
    authorized_keys: &std::path::Path,
    config_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, IsTerminal};
    let runtime = tokio::runtime::Runtime::new()?;
    let pairing = match runtime.block_on(pair::prepare(options)) {
        Err(e @ PairError::SshdNotRunning { .. }) => {
            return Err(format!("{e}.\n{}", pair::sshd_help()).into());
        }
        result => result?,
    };
    let text = pairing.encode();
    let ssh = &pairing.ssh;
    println!("Pairing {} (host id {})", pairing.label, pairing.host_id);
    for hop in ssh.jumps.iter().chain([&ssh.host]) {
        let pq = if hop.pq {
            "post-quantum"
        } else {
            "classic key exchange"
        };
        println!(
            "  {}@{}:{}  {}  {pq}",
            hop.user, hop.host, hop.port, hop.host_key
        );
    }
    if !ssh.host.pq {
        println!(
            "  Note: this machine's OpenSSH does not offer post-quantum key exchange \
             (OpenSSH 9.9 or newer does)."
        );
    }
    if ssh.jumps.is_empty()
        && ssh.host.host.parse::<std::net::IpAddr>().is_err()
        && let Some(ip) = pair::lan_address()
    {
        println!(
            "  If the phone cannot resolve {}, run again with --host {ip}",
            ssh.host.host
        );
    }
    if !std::path::Path::new(&ssh.socket).exists() {
        println!(
            "  kelpie-bridge is not running ({} does not exist): start it with `kelpie-bridge run`.",
            ssh.socket
        );
    }
    println!();
    print!(
        "{}",
        pair::render_qr(&text, std::io::stdout().is_terminal())
    );
    println!("\nIn the app, add a host and scan this code, or paste this text:\n\n{text}\n");
    println!("The app then shows its key. Paste it here and press Enter (Ctrl-D to stop):");
    let mut line = String::new();
    loop {
        line.clear();
        if std::io::stdin().lock().read_line(&mut line)? == 0 {
            println!(
                "\nNo key received. Later, run: kelpie-bridge devices authorize '<key from the app>'"
            );
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        match DevicePublicKey::parse(&line) {
            Ok(key) => {
                authorize(authorized_keys, &key, config_path)?;
                if !ssh.jumps.is_empty() {
                    println!(
                        "\nAlso add this line to ~/.ssh/authorized_keys on each jump host:\n{}",
                        devices::authorized_line(&key)
                    );
                }
                return Ok(());
            }
            Err(e) => println!("That is not a device key ({e}). Paste the line the app shows:"),
        }
    }
}

fn report_authorized(path: &std::path::Path, key: &DevicePublicKey, result: Authorized) {
    let name = if key.comment.is_empty() {
        "device"
    } else {
        &key.comment
    };
    match result {
        Authorized::Added => println!(
            "Authorized {name} ({}) in {}.",
            key.fingerprint,
            path.display()
        ),
        Authorized::AlreadyPresent => println!(
            "{name} ({}) is already in {}.",
            key.fingerprint,
            path.display()
        ),
    }
}

fn authorized_keys_path(given: Option<PathBuf>) -> Result<PathBuf, &'static str> {
    given
        .or_else(devices::default_authorized_keys)
        .ok_or("cannot determine the home directory; pass --authorized-keys")
}

fn current_user() -> Result<String, &'static str> {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .map_err(|_| "cannot determine the current user; pass --user")
}

fn full_hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

async fn cancel_on_signal(shutdown: CancellationToken) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    tracing::info!("shutting down");
    shutdown.cancel();
}

fn hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .split('.')
        .next()
        .unwrap_or("kelpie")
        .to_owned()
}

/// Logs to stderr: colour only on a terminal; under systemd (journald) also without timestamps,
/// which the journal adds itself.
fn init_logging() {
    use std::io::IsTerminal;
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("KELPIE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal());
    if std::env::var_os("JOURNAL_STREAM").is_some() {
        builder.without_time().init();
    } else {
        builder.init();
    }
}
