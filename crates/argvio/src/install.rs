//! The per-install identifier.

use std::fs;
use std::path::{Path, PathBuf};

use crate::consent_file::{create_private_dir, default_consent_path, write_private_file};

const INSTALL_ID_FILE: &str = "argvio-install-id";

/// Where the install ID is stored, resolved from the builder's settings.
#[derive(Clone, Debug, Default)]
pub(crate) enum InstallIdPath {
    /// Next to the consent file, in the CLI's config directory.
    #[default]
    Default,
    /// An explicit path.
    Path(PathBuf),
    /// No install ID: nothing is read or written.
    None,
}

/// Resolves the install ID file path, `None` when there should be none.
pub(crate) fn resolve_install_id_path(setting: &InstallIdPath, cli_name: &str) -> Option<PathBuf> {
    match setting {
        InstallIdPath::None => None,
        InstallIdPath::Path(p) => Some(p.clone()),
        InstallIdPath::Default => {
            let consent = default_consent_path(cli_name)?;
            Some(consent.parent()?.join(INSTALL_ID_FILE))
        }
    }
}

/// Reads the install ID at `path`, or creates and stores a fresh random one.
/// Returns an empty string when it can be neither read nor written, in which
/// case no install ID is sent.
/// The environment variable that sets the install ID instead of the stored
/// one: a UUID. Meant for long-running processes in containers, whose file
/// system (and so the stored ID) is lost on every restart, which would count
/// each restart as a new install. An invalid value is ignored, and so is the
/// variable when install IDs are turned off.
pub const INSTALL_ID_ENV_VAR: &str = "ARGVIO_INSTALL_ID";

pub(crate) fn load_or_create_install_id(path: Option<&Path>) -> String {
    let Some(path) = path else { return String::new() };
    if let Ok(v) = std::env::var(INSTALL_ID_ENV_VAR) {
        let id = v.trim().to_ascii_lowercase();
        if valid_install_id(&id) {
            return id;
        }
    }
    if let Ok(existing) = fs::read_to_string(path) {
        let id = existing.trim();
        if valid_install_id(id) {
            return id.to_string();
        }
    }
    let id = new_uuid();
    if id.is_empty() {
        return String::new();
    }
    if let Some(dir) = path.parent() {
        if create_private_dir(dir).is_err() {
            return String::new();
        }
    }
    if write_private_file(path, format!("{id}\n").as_bytes()).is_err() {
        return String::new();
    }
    id
}

/// An install ID is a lower-case hyphenated UUID.
pub(crate) fn valid_install_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

/// A random (version 4) UUID, `""` if the OS has no randomness to give.
pub(crate) fn new_uuid() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        return String::new();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A random 128-bit identifier as 32 hex characters, `""` on failure.
pub(crate) fn new_session_id() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        return String::new();
    }
    hex(&b)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_is_valid_and_unique() {
        let a = new_uuid();
        let b = new_uuid();
        assert!(valid_install_id(&a), "{a}");
        assert_ne!(a, b);
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn session_id_is_32_hex() {
        let s = new_session_id();
        assert_eq!(s.len(), 32);
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn creates_then_reuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg").join(INSTALL_ID_FILE);
        let first = load_or_create_install_id(Some(&path));
        assert!(valid_install_id(&first));
        assert_eq!(load_or_create_install_id(Some(&path)), first);
    }

    #[test]
    fn replaces_a_corrupt_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(INSTALL_ID_FILE);
        fs::write(&path, "not-a-uuid").unwrap();
        let id = load_or_create_install_id(Some(&path));
        assert!(valid_install_id(&id));
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), id);
    }

    #[test]
    fn no_path_means_no_id() {
        assert_eq!(load_or_create_install_id(None), "");
        assert!(resolve_install_id_path(&InstallIdPath::None, "x").is_none());
    }

    #[test]
    fn rejects_uppercase_and_wrong_shape() {
        assert!(!valid_install_id("ABCDEFAB-ABCD-4BCD-8BCD-ABCDEFABCDEF"));
        assert!(!valid_install_id("short"));
        assert!(!valid_install_id("0123456789abcdef0123456789abcdef0123"));
    }
}
