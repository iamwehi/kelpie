//! Supported herdr versions (`docs/VERIFY.md` §1.8).

use crate::{Pong, generated::SCHEMA_PROTOCOL};

/// Lowest supported herdr version (inclusive), as (major, minor).
pub const MIN_SUPPORTED: (u64, u64) = (0, 9);
/// First unsupported herdr version (exclusive), as (major, minor).
pub const MAX_EXCLUSIVE: (u64, u64) = (0, 10);

/// Outcome of checking a server's version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    /// Within the supported range and on the protocol the schema was taken from.
    Supported,
    /// Within the supported range, but a different binary-protocol number: probably fine for the
    /// JSON API, worth a warning.
    ProtocolDiffers { server: u32 },
}

/// The server's version is outside the supported range.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("herdr {version} is not supported (supported: >= {}.{}, < {}.{})",
        MIN_SUPPORTED.0, MIN_SUPPORTED.1, MAX_EXCLUSIVE.0, MAX_EXCLUSIVE.1)]
pub struct Unsupported {
    pub version: String,
}

/// Checks `pong` against the supported range.
pub fn check(pong: &Pong) -> Result<Compatibility, Unsupported> {
    let unsupported = || Unsupported {
        version: pong.version.clone(),
    };
    let core = pong.version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.').map(str::parse::<u64>);
    let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
        return Err(unsupported());
    };
    if (major, minor) < MIN_SUPPORTED || (major, minor) >= MAX_EXCLUSIVE {
        return Err(unsupported());
    }
    Ok(if pong.protocol == SCHEMA_PROTOCOL {
        Compatibility::Supported
    } else {
        Compatibility::ProtocolDiffers {
            server: pong.protocol,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pong(version: &str, protocol: u32) -> Pong {
        Pong {
            version: version.into(),
            protocol,
        }
    }

    #[test]
    fn accepts_0_9_x() {
        assert_eq!(check(&pong("0.9.5", 22)), Ok(Compatibility::Supported));
        assert_eq!(
            check(&pong("0.9.0-preview.1", 23)),
            Ok(Compatibility::ProtocolDiffers { server: 23 })
        );
    }

    #[test]
    fn rejects_others() {
        for v in ["0.8.2", "0.10.0", "1.0.0", "garbage", ""] {
            assert!(check(&pong(v, 22)).is_err(), "{v}");
        }
    }

    #[test]
    fn ignores_patch_and_build_metadata() {
        for v in ["0.9", "0.9.5+build", "0.9.5-extra", "0.9.99"] {
            assert_eq!(check(&pong(v, 22)), Ok(Compatibility::Supported), "{v}");
        }
    }
}
