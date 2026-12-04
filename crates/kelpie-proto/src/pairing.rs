//! The pairing payload printed by `kelpie-bridge pair` (as a QR code and as text) and read by
//! the app.
//!
//! Text form: `KELPIE1 <checksum> <json>`, where `<checksum>` is the first 4 bytes of the
//! SHA-256 of `<json>` in lowercase hex. The checksum catches truncated or mistyped pastes; QR
//! codes have their own error correction.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Prefix of the text form.
pub const PREFIX: &str = "KELPIE1";

/// What the app needs to add a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    /// Bridge id (`/v1/info` `host_id`).
    pub host_id: String,
    pub label: String,
    /// How to reach the bridge.
    pub ssh: SshPairing,
}

/// SSH route to the bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshPairing {
    /// The bridge's machine, as reachable from the last jump host (or from the phone).
    #[serde(flatten)]
    pub host: PairingHop,
    /// Absolute path of the bridge socket.
    pub socket: String,
    /// Jump hosts, in connection order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jumps: Vec<PairingHop>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Host key fingerprint, `SHA256:…`.
    pub host_key: String,
    /// The server offers post-quantum key exchange; the app then refuses anything else.
    #[serde(default)]
    pub pq: bool,
}

/// Why a pairing text was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    /// Not a Kelpie pairing code at all.
    #[error("this is not a Kelpie pairing code")]
    NotPairing,
    /// A newer format than this app understands.
    #[error("this pairing code needs a newer version of Kelpie")]
    Version,
    /// Damaged in transit.
    #[error("the pairing code is damaged (checksum mismatch); copy it again")]
    Checksum,
    /// Well-formed but unusable.
    #[error("invalid pairing code: {0}")]
    Invalid(String),
}

fn checksum(json: &str) -> String {
    Sha256::digest(json.as_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Pairing {
    pub fn encode(&self) -> String {
        let json = serde_json::to_string(self).expect("pairing serializes");
        format!("{PREFIX} {} {json}", checksum(&json))
    }

    /// Parses and checks the text form. Surrounding whitespace is ignored.
    pub fn decode(text: &str) -> Result<Self, PairingError> {
        let text = text.trim();
        let mut parts = text.splitn(3, ' ');
        let prefix = parts.next().unwrap_or_default();
        if !prefix.starts_with("KELPIE") {
            return Err(PairingError::NotPairing);
        }
        if prefix != PREFIX {
            return Err(PairingError::Version);
        }
        let (Some(sum), Some(json)) = (parts.next(), parts.next()) else {
            return Err(PairingError::Checksum);
        };
        if checksum(json) != sum {
            return Err(PairingError::Checksum);
        }
        let pairing: Self =
            serde_json::from_str(json).map_err(|e| PairingError::Invalid(e.to_string()))?;
        pairing.validate()?;
        Ok(pairing)
    }

    fn validate(&self) -> Result<(), PairingError> {
        let invalid = |why: &str| Err(PairingError::Invalid(why.to_owned()));
        if self.host_id.is_empty() || self.label.is_empty() {
            return invalid("missing host id or label");
        }
        if !self.ssh.socket.starts_with('/') {
            return invalid("the bridge socket path must be absolute");
        }
        for hop in self.ssh.jumps.iter().chain([&self.ssh.host]) {
            if hop.host.is_empty() || hop.user.is_empty() || hop.port == 0 {
                return invalid("a hop is missing its host, user or port");
            }
            if !hop.host_key.starts_with("SHA256:") {
                return invalid("host key fingerprints must start with SHA256:");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Pairing {
        Pairing {
            host_id: "abc123".into(),
            label: "devbox".into(),
            ssh: SshPairing {
                host: PairingHop {
                    host: "devbox.lan".into(),
                    port: 22,
                    user: "ann".into(),
                    host_key: "SHA256:Pv4Y6sPI9lqaYEI5VtoZRYbHEERpMlS5dJz6n/CI++8".into(),
                    pq: true,
                },
                socket: "/run/user/1000/kelpie/bridge.sock".into(),
                jumps: vec![],
            },
        }
    }

    #[test]
    fn round_trips() {
        let text = sample().encode();
        assert!(text.starts_with("KELPIE1 "));
        assert!(!text.contains('\n'));
        assert_eq!(Pairing::decode(&format!("  {text}\n")).unwrap(), sample());
    }

    #[test]
    fn detects_damage_and_foreign_text() {
        let text = sample().encode();
        let damaged = text.replace("devbox.lan", "devbox.lam");
        assert_eq!(Pairing::decode(&damaged), Err(PairingError::Checksum));
        assert_eq!(
            Pairing::decode(&text[..text.len() - 5]),
            Err(PairingError::Checksum)
        );
        assert_eq!(
            Pairing::decode("https://example.org"),
            Err(PairingError::NotPairing)
        );
        assert_eq!(
            Pairing::decode(&text.replacen("KELPIE1", "KELPIE2", 1)),
            Err(PairingError::Version)
        );
        assert_eq!(Pairing::decode("KELPIE"), Err(PairingError::Version));
    }

    #[test]
    fn rejects_unusable_payloads() {
        let mut p = sample();
        p.ssh.socket = "bridge.sock".into();
        assert!(matches!(
            Pairing::decode(&p.encode()),
            Err(PairingError::Invalid(_))
        ));
        let mut p = sample();
        p.ssh.jumps.push(PairingHop {
            host_key: "MD5:aa".into(),
            ..p.ssh.host.clone()
        });
        assert!(matches!(
            Pairing::decode(&p.encode()),
            Err(PairingError::Invalid(_))
        ));
        let mut p = sample();
        p.host_id.clear();
        assert!(matches!(
            Pairing::decode(&p.encode()),
            Err(PairingError::Invalid(_))
        ));
        let mut p = sample();
        p.label.clear();
        assert!(matches!(
            Pairing::decode(&p.encode()),
            Err(PairingError::Invalid(_))
        ));
        let mut p = sample();
        p.ssh.host.port = 0;
        assert!(matches!(
            Pairing::decode(&p.encode()),
            Err(PairingError::Invalid(_))
        ));
    }

    #[test]
    fn uppercase_checksum_is_rejected() {
        let text = sample().encode();
        let (head, json) = text.rsplit_once(' ').unwrap();
        let (prefix, sum) = head.split_once(' ').unwrap();
        let mut flipped: Vec<char> = sum.chars().collect();
        let idx = flipped
            .iter()
            .position(|c| c.is_ascii_alphabetic())
            .expect("checksum hex");
        flipped[idx] = flipped[idx].to_ascii_uppercase();
        let flipped: String = flipped.into_iter().collect();
        assert_eq!(
            Pairing::decode(&format!("{prefix} {flipped} {json}")),
            Err(PairingError::Checksum)
        );
    }
}
