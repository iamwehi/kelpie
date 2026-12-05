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
    // A line copied from authorized_keys already carries the prefix.
    let comment = key
        .comment
        .strip_prefix(COMMENT_PREFIX)
        .unwrap_or(&key.comment);
    let name = safe_name(comment);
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

/// A device key found in `authorized_keys`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    /// The name after [`COMMENT_PREFIX`].
    pub name: String,
    /// `SHA256:…`.
    pub fingerprint: String,
    /// The id the device's requests carry ([`kelpie_proto::device_id`]).
    pub device_id: String,
}

/// The Kelpie device keys in `path` (none when it does not exist).
pub fn list(path: &Path) -> Result<Vec<PairedDevice>, DeviceError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(DeviceError {
                path: path.to_owned(),
                source,
            });
        }
    };
    let mut devices: Vec<PairedDevice> = Vec::new();
    for device in text.lines().filter_map(paired_device) {
        if !devices.iter().any(|d| d.fingerprint == device.fingerprint) {
            devices.push(device);
        }
    }
    Ok(devices)
}

/// The device on a line written by [`authorize`], if it is one.
fn paired_device(line: &str) -> Option<PairedDevice> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let at = fields.iter().position(|f| *f == "ssh-ed25519")?;
    let blob = fields.get(at + 1)?;
    let name = fields.get(at + 2)?.strip_prefix(COMMENT_PREFIX)?;
    let key = DevicePublicKey::parse(&format!("ssh-ed25519 {blob}")).ok()?;
    Some(PairedDevice {
        name: name.to_owned(),
        device_id: kelpie_proto::device_id(&key.fingerprint),
        fingerprint: key.fingerprint,
    })
}

/// Why [`find`] found no single device.
#[derive(Debug, thiserror::Error)]
pub enum FindError {
    #[error("no paired device matches {0:?}; `kelpie-bridge devices list` shows them")]
    NotFound(String),
    #[error(
        "several devices are named {query:?}; give the fingerprint of the one to remove:\n{choices}"
    )]
    Ambiguous { query: String, choices: String },
}

/// The device `query` names: its fingerprint (with or without `SHA256:`), its device id, or its
/// name (as given at pairing, or as written in the file).
pub fn find<'a>(devices: &'a [PairedDevice], query: &str) -> Result<&'a PairedDevice, FindError> {
    let query = query.trim();
    let bare = query.strip_prefix("SHA256:").unwrap_or(query);
    if let Some(device) = devices
        .iter()
        .find(|d| d.fingerprint.strip_prefix("SHA256:") == Some(bare) || d.device_id == query)
    {
        return Ok(device);
    }
    let name = safe_name(query);
    let named: Vec<&PairedDevice> = devices
        .iter()
        .filter(|d| d.name == query || d.name == name)
        .collect();
    match named.as_slice() {
        [] => Err(FindError::NotFound(query.to_owned())),
        [one] => Ok(one),
        many => Err(FindError::Ambiguous {
            query: query.to_owned(),
            choices: many
                .iter()
                .map(|d| format!("  {}  {}", d.name, d.fingerprint))
                .collect::<Vec<_>>()
                .join("\n"),
        }),
    }
}

/// Removes every line of `path` holding the device key with `fingerprint`, leaving the others
/// exactly as they were; returns how many went. A symlinked file is rewritten where it points.
pub fn remove(path: &Path, fingerprint: &str) -> Result<usize, DeviceError> {
    let real = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(DeviceError {
                path: path.to_owned(),
                source,
            });
        }
    };
    let err = |source| DeviceError {
        path: real.clone(),
        source,
    };
    let text = fs::read_to_string(&real).map_err(err)?;
    let mut kept = String::with_capacity(text.len());
    let mut removed = 0;
    for line in text.split_inclusive('\n') {
        if paired_device(line).is_some_and(|d| d.fingerprint == fingerprint) {
            removed += 1;
        } else {
            kept.push_str(line);
        }
    }
    if removed > 0 {
        crate::files::write_private(&real, kept.as_bytes()).map_err(err)?;
    }
    Ok(removed)
}

/// `name` as [`authorized_line`] writes it.
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._@-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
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
        authorize(&path, &device("kelpie-device:copied")).unwrap();
        authorize(&path, &device(&"a".repeat(80))).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].ends_with(" kelpie-device:device"), "{}", lines[0]);
        assert!(lines[1].ends_with(" kelpie-device:___"), "{}", lines[1]);
        assert!(lines[2].ends_with(" kelpie-device:copied"), "{}", lines[2]);
        let suffix = lines[3].rsplit_once("kelpie-device:").unwrap().1;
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

    #[test]
    fn lists_finds_and_removes_device_keys_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authorized_keys");
        fs::write(
            &path,
            "# my keys\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwn me@laptop",
        )
        .unwrap();
        let (pixel, tablet, other) = (device("Pixel 9 (ann)"), device("tablet"), device("tablet"));
        for key in [&pixel, &tablet, &other] {
            authorize(&path, key).unwrap();
        }
        let devices = list(&path).unwrap();
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].name, "Pixel_9__ann_");
        assert_eq!(devices[0].fingerprint, pixel.fingerprint);
        assert_eq!(
            devices[0].device_id,
            kelpie_proto::device_id(&pixel.fingerprint)
        );
        assert_eq!(devices[0].device_id.len(), 16);

        // By the name given at pairing, the written name, the fingerprint (with or without its
        // prefix) or the device id.
        for query in [
            "Pixel 9 (ann)",
            "Pixel_9__ann_",
            &pixel.fingerprint,
            &devices[0].device_id,
        ] {
            assert_eq!(
                find(&devices, query).unwrap().fingerprint,
                pixel.fingerprint,
                "{query}"
            );
        }
        let bare = pixel.fingerprint.strip_prefix("SHA256:").unwrap();
        assert_eq!(find(&devices, bare).unwrap().fingerprint, pixel.fingerprint);
        assert!(matches!(
            find(&devices, "tablet"),
            Err(FindError::Ambiguous { .. })
        ));
        assert!(matches!(
            find(&devices, "laptop"),
            Err(FindError::NotFound(_))
        ));

        let before = fs::read_to_string(&path).unwrap();
        assert_eq!(remove(&path, &tablet.fingerprint).unwrap(), 1);
        assert_eq!(remove(&path, &tablet.fingerprint).unwrap(), 0);
        let after = fs::read_to_string(&path).unwrap();
        let expected: String = before
            .split_inclusive('\n')
            .filter(|l| !l.contains(tablet.key.split(' ').nth(1).unwrap()))
            .collect();
        assert_eq!(after, expected);
        assert!(
            after.starts_with("# my keys\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwn me@laptop\n")
        );
        let left: Vec<_> = list(&path)
            .unwrap()
            .into_iter()
            .map(|d| d.fingerprint)
            .collect();
        assert_eq!(left, [pixel.fingerprint.clone(), other.fingerprint.clone()]);
    }

    #[test]
    fn removal_writes_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles-authorized_keys");
        let link = dir.path().join("authorized_keys");
        let key = device("phone");
        authorize(&real, &key).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(remove(&link, &key.fingerprint).unwrap(), 1);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "");
        assert_eq!(
            remove(&dir.path().join("missing"), &key.fingerprint).unwrap(),
            0
        );
    }
}
