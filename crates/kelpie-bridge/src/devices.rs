//! Device keys in the user's `authorized_keys`.
//!
//! A device key may only open forwarding channels: no shell, no commands, no PTY, no agent or X11
//! forwarding. That is enough to reach the bridge socket (and to use this machine as a jump
//! host). `docs/VERIFY.md` §2 records the tests of this restriction against OpenSSH.

use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use kelpie_core::ssh::DevicePublicKey;

/// `authorized_keys` options for a device key.
pub const KEY_OPTIONS: &str = r#"restrict,port-forwarding,command="false""#;

/// Comment prefix that marks Kelpie device keys.
pub const COMMENT_PREFIX: &str = "kelpie-device:";

/// Errors updating `authorized_keys`.
#[derive(Debug, thiserror::Error)]
#[error("cannot update {}: {source}", path.display())]
pub struct DeviceError {
    path: PathBuf,
    source: io::Error,
}

/// What [`authorize`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authorized {
    Added,
    /// The key was already in the file; nothing changed.
    AlreadyPresent,
}

/// The default `authorized_keys` of the current user (`~/.ssh/authorized_keys`).
pub fn default_authorized_keys() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh").join("authorized_keys"))
}

/// The `authorized_keys` line for `key`.
pub fn authorized_line(key: &DevicePublicKey) -> String {
    let name: String = key
        .comment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._@-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let name = if name.is_empty() { "device" } else { &name };
    format!("{KEY_OPTIONS} {} {COMMENT_PREFIX}{name}", key.key)
}

/// Appends `key` to `path` with [`KEY_OPTIONS`], creating the file (0600) and its directory
/// (0700) if needed.
pub fn authorize(path: &Path, key: &DevicePublicKey) -> Result<Authorized, DeviceError> {
    let err = |source| DeviceError {
        path: path.to_owned(),
        source,
    };
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(err(e)),
    };
    let blob = key.key.split(' ').nth(1).expect("algorithm and key data");
    if existing
        .lines()
        .any(|line| line.split_whitespace().any(|field| field == blob))
    {
        return Ok(Authorized::AlreadyPresent);
    }
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(err)?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(err)?;
    let mut line = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        line.push('\n');
    }
    line += &authorized_line(key);
    line.push('\n');
    file.write_all(line.as_bytes()).map_err(err)?;
    Ok(Authorized::Added)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use kelpie_core::ssh::ClientKey;

    use super::*;

    fn device(comment: &str) -> DevicePublicKey {
        DevicePublicKey::parse(&ClientKey::generate(comment).unwrap().public_openssh()).unwrap()
    }

    #[test]
    fn appends_restricted_line_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh").join("authorized_keys");
        let key = device("Pixel 9 (ann)");
        assert_eq!(authorize(&path, &key).unwrap(), Authorized::Added);
        assert_eq!(authorize(&path, &key).unwrap(), Authorized::AlreadyPresent);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.starts_with(r#"restrict,port-forwarding,command="false" ssh-ed25519 "#));
        assert!(text.trim_end().ends_with(" kelpie-device:Pixel_9__ann_"));
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }

    #[test]
    fn keeps_existing_lines_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authorized_keys");
        fs::write(&path, "ssh-ed25519 AAAAexisting me@laptop").unwrap();
        authorize(&path, &device("phone")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "ssh-ed25519 AAAAexisting me@laptop");
        assert!(lines[1].contains("kelpie-device:phone"));
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn comment_falls_back_when_empty_and_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authorized_keys");
        authorize(&path, &device("")).unwrap();
        authorize(&path, &device("!!!")).unwrap();
        authorize(&path, &device(&"a".repeat(80))).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].ends_with(" kelpie-device:device"), "{}", lines[0]);
        assert!(lines[1].ends_with(" kelpie-device:___"), "{}", lines[1]);
        let suffix = lines[2].rsplit_once("kelpie-device:").unwrap().1;
        assert_eq!(suffix, "a".repeat(64));
    }

    #[test]
    fn same_blob_on_a_foreign_line_is_already_present() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authorized_keys");
        let key = DevicePublicKey::parse(&ClientKey::generate("phone").unwrap().public_openssh())
            .unwrap();
        let blob = key.key.split_whitespace().nth(1).unwrap();
        let line = format!("ssh-ed25519 {blob} not-kelpie");
        fs::write(&path, &line).unwrap();
        assert_eq!(authorize(&path, &key).unwrap(), Authorized::AlreadyPresent);
        assert_eq!(fs::read_to_string(&path).unwrap(), line);
    }
}
