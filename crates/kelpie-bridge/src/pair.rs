//! `kelpie-bridge pair`: builds the pairing payload from this machine's SSH server and renders
//! it for the terminal.

use std::path::PathBuf;

use kelpie_core::ssh::{HopSpec, PQ_KEX, SshError, probe};
use kelpie_proto::pairing::{Pairing, PairingHop, SshPairing};

/// What goes into the pairing payload besides what the SSH servers report.
#[derive(Debug, Clone)]
pub struct PairOptions {
    pub host_id: String,
    pub label: String,
    /// Absolute path of the bridge socket.
    pub socket: PathBuf,
    /// Name or address the phone (or the last jump host) uses to reach this machine.
    pub host: String,
    pub port: u16,
    /// Login user on this machine (and the default user on jump hosts).
    pub user: String,
    /// Jump hosts, in connection order.
    pub jumps: Vec<HopSpec>,
}

/// Why a pairing payload could not be built.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    /// Nothing listens on the SSH port.
    #[error("no SSH server is listening on port {port} of this machine")]
    SshdNotRunning { port: u16 },
    /// The local SSH server misbehaved.
    #[error("cannot check this machine's SSH server: {0}")]
    LocalProbe(#[source] Box<SshError>),
    /// A jump host could not be checked and no fingerprint was given for it.
    #[error(
        "cannot reach jump host {hop} to read its host key ({source}); give it as {hop}=SHA256:…"
    )]
    JumpUnreachable {
        /// The jump host as given.
        hop: String,
        #[source]
        source: Box<SshError>,
    },
    /// A jump host presented a different key than the one given.
    #[error("jump host {hop} presents host key {actual}, not the {expected} you gave")]
    JumpKeyMismatch {
        hop: String,
        /// Fingerprint given on the command line.
        expected: String,
        /// Fingerprint the server presented.
        actual: String,
    },
    /// The socket path is relative.
    #[error("the bridge socket path {0} is not absolute")]
    RelativeSocket(PathBuf),
}

/// Checks this machine's SSH server (and each jump host) and builds the pairing payload.
pub async fn prepare(options: &PairOptions) -> Result<Pairing, PairError> {
    if !options.socket.is_absolute() {
        return Err(PairError::RelativeSocket(options.socket.clone()));
    }
    let local = match probe("127.0.0.1", options.port).await {
        Ok(local) => local,
        // sshd may listen only on a specific address.
        Err(SshError::Unreachable { .. }) => {
            probe(&options.host, options.port)
                .await
                .map_err(|e| match e {
                    SshError::Unreachable { .. } => {
                        PairError::SshdNotRunning { port: options.port }
                    }
                    e => PairError::LocalProbe(Box::new(e)),
                })?
        }
        Err(e) => return Err(PairError::LocalProbe(Box::new(e))),
    };
    let mut jumps = Vec::with_capacity(options.jumps.len());
    for spec in &options.jumps {
        let shown = format!("{}:{}", spec.host, spec.port);
        let (host_key, pq) = match (probe(&spec.host, spec.port).await, &spec.host_key) {
            (Ok(found), Some(given)) if found.host_key != *given => {
                return Err(PairError::JumpKeyMismatch {
                    hop: shown,
                    expected: given.clone(),
                    actual: found.host_key,
                });
            }
            (Ok(found), _) => (found.host_key, found.kex == PQ_KEX),
            // Not reachable from here (e.g. only from outside): trust the given fingerprint and
            // prefer, but do not require, post-quantum key exchange.
            (Err(_), Some(given)) => (given.clone(), false),
            (Err(source), None) => {
                return Err(PairError::JumpUnreachable {
                    hop: shown,
                    source: Box::new(source),
                });
            }
        };
        jumps.push(PairingHop {
            host: spec.host.clone(),
            port: spec.port,
            user: spec.user.clone().unwrap_or_else(|| options.user.clone()),
            host_key,
            pq,
        });
    }
    Ok(Pairing {
        host_id: options.host_id.clone(),
        label: options.label.clone(),
        ssh: SshPairing {
            host: PairingHop {
                host: options.host.clone(),
                port: options.port,
                user: options.user.clone(),
                host_key: local.host_key,
                pq: local.kex == PQ_KEX,
            },
            socket: options.socket.to_string_lossy().into_owned(),
            jumps,
        },
    })
}

/// Renders `text` as a QR code of half-block characters. With `ansi`, dark modules are forced to
/// black on white so the code scans on dark terminal themes too.
pub fn render_qr(text: &str, ansi: bool) -> String {
    use qrcode::{EcLevel, QrCode, render::unicode::Dense1x2};
    let code =
        QrCode::with_error_correction_level(text, EcLevel::L).expect("payload fits a QR code");
    let image = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Dark)
        .light_color(Dense1x2::Light)
        .quiet_zone(true)
        .build();
    if !ansi {
        return image;
    }
    image
        .lines()
        .map(|line| format!("\x1b[30;107m{line}\x1b[0m\n"))
        .collect()
}

/// How to turn on the SSH server on this OS.
pub fn sshd_help() -> &'static str {
    if cfg!(target_os = "macos") {
        "Turn on Remote Login: System Settings › General › Sharing › Remote Login.\n\
         Under \"Allow access for\", choose \"Only these users\" and keep just your account.\n\
         (From a terminal: sudo systemsetup -setremotelogin on)"
    } else {
        "Install and start OpenSSH's server, for example:\n  \
         sudo apt install openssh-server && sudo systemctl enable --now ssh    # Debian, Ubuntu\n  \
         sudo systemctl enable --now sshd                                      # Fedora, Arch, openSUSE"
    }
}

/// This machine's address on the network that holds the default route, if any. No packet is
/// sent: connecting a UDP socket only selects a route.
pub fn lan_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_codes_are_rectangular_and_colour_forced() {
        let plain = render_qr("KELPIE1 00000000 {}", false);
        let widths: Vec<_> = plain.lines().map(|l| l.chars().count()).collect();
        assert!(widths.iter().all(|w| *w == widths[0]));
        let ansi = render_qr("KELPIE1 00000000 {}", true);
        assert!(
            ansi.lines()
                .all(|l| l.starts_with("\x1b[30;107m") && l.ends_with("\x1b[0m"))
        );
    }

    #[tokio::test]
    async fn relative_socket_is_rejected_before_probing() {
        let options = PairOptions {
            host_id: "h".into(),
            label: "l".into(),
            socket: "bridge.sock".into(),
            host: "localhost".into(),
            port: 1,
            user: "u".into(),
            jumps: vec![],
        };
        assert!(matches!(
            prepare(&options).await,
            Err(PairError::RelativeSocket(_))
        ));
    }
}
