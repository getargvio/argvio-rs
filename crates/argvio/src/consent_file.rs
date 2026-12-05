//! The reference file-based consent provider.

use std::fs;
use std::path::{Path, PathBuf};

use crate::consent::ConsentProvider;
use crate::error::Error;
use crate::tier::Tier;

/// File name of the consent file inside the CLI's config directory.
pub(crate) const CONSENT_FILE: &str = "argvio-consent.json";

/// Reads the consent tier from a small JSON file, `{"tier":"basic"}`, at a
/// conventional per-CLI config location.
///
/// The default path is `<config dir>/<cli_name>/argvio-consent.json`, where
/// the config dir is `$XDG_CONFIG_HOME` (or `~/.config`) on Linux and other
/// Unixes, `~/Library/Application Support` on macOS and `%AppData%` on
/// Windows. Namespacing under the vendor's own CLI name avoids collisions
/// between unrelated CLIs that embed this SDK. The format is the same one the
/// Go and Node SDKs read and write.
#[derive(Clone, Debug)]
pub struct FileConsentProvider {
    path: Option<PathBuf>,
}

impl FileConsentProvider {
    /// Builds a provider namespaced under `cli_name`, which should match the
    /// CLI's own config directory name (typically the binary name).
    pub fn new(cli_name: &str) -> Self {
        FileConsentProvider { path: default_consent_path(cli_name) }
    }

    /// Builds a provider that reads and writes exactly `path`.
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        FileConsentProvider { path: Some(path.into()) }
    }

    /// The resolved config file path, mostly for diagnostics and tests.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Persists `tier` as the chosen consent tier, creating the parent
    /// directory if needed. Intended for a vendor's first-run consent prompt;
    /// it does not enforce any ceiling, since it records the user's own
    /// explicit choice.
    pub fn store(&self, tier: Tier) -> Result<(), Error> {
        let path = self.path.as_deref().ok_or(Error::NoConsentFile)?;
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        write_private_file(path, format!("{{\"tier\":\"{}\"}}", tier.as_str()).as_bytes())?;
        Ok(())
    }
}

impl ConsentProvider for FileConsentProvider {
    /// A missing, unreadable or malformed file resolves as an error (never a
    /// panic), so place this provider in a
    /// [`chain_providers`](crate::chain_providers) with a sane fallback.
    fn resolve(&self) -> Result<Tier, Error> {
        let path = self.path.as_deref().ok_or(Error::NoConsentFile)?;
        let data = fs::read_to_string(path)?;
        let value = json_string_field(&data, "tier").ok_or(Error::UnknownTierValue)?;
        Tier::parse(&value).ok_or(Error::UnknownTierValue)
    }
}

/// The per-user config directory, without any extra dependency.
pub(crate) fn user_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        non_empty_env("APPDATA").map(PathBuf::from)
    }
    #[cfg(target_os = "macos")]
    {
        non_empty_env("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(x) = non_empty_env("XDG_CONFIG_HOME") {
            let p = PathBuf::from(x);
            if p.is_absolute() {
                return Some(p);
            }
        }
        non_empty_env("HOME").map(|h| PathBuf::from(h).join(".config"))
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub(crate) fn default_consent_path(cli_name: &str) -> Option<PathBuf> {
    let name = if cli_name.is_empty() { "argvio" } else { cli_name };
    Some(user_config_dir()?.join(name).join(CONSENT_FILE))
}

pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

pub(crate) fn write_private_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    {
        fs::write(path, data)
    }
}

/// Extracts the string value of the top-level `key` from a flat JSON object.
/// The consent file is one small object with one string field, so this avoids
/// a JSON dependency; anything it can't parse is `None`.
fn json_string_field(src: &str, key: &str) -> Option<String> {
    let mut chars = src.trim().chars().peekable();
    if chars.next()? != '{' {
        return None;
    }
    loop {
        skip_ws(&mut chars);
        match chars.peek()? {
            '}' => return None,
            ',' => {
                chars.next();
                continue;
            }
            _ => {}
        }
        let k = read_json_string(&mut chars)?;
        skip_ws(&mut chars);
        if chars.next()? != ':' {
            return None;
        }
        skip_ws(&mut chars);
        if chars.peek()? == &'"' {
            let v = read_json_string(&mut chars)?;
            if k == key {
                return Some(v);
            }
        } else {
            // Skip a scalar value (number, bool, null); nested values are not
            // part of the consent format.
            while let Some(c) = chars.peek() {
                if *c == ',' || *c == '}' {
                    break;
                }
                if *c == '{' || *c == '[' {
                    return None;
                }
                chars.next();
            }
        }
    }
}

fn skip_ws(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
}

fn read_json_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                // \uXXXX and other escapes never appear in a tier value; a
                // value containing them can't be a known tier anyway.
                _ => out.push('\u{fffd}'),
            },
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_then_resolve_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = FileConsentProvider::with_path(dir.path().join("nested").join(CONSENT_FILE));
        p.store(Tier::Basic).unwrap();
        assert_eq!(p.resolve().unwrap(), Tier::Basic);
        p.store(Tier::OptIn).unwrap();
        assert_eq!(p.resolve().unwrap(), Tier::OptIn);
    }

    #[cfg(unix)]
    #[test]
    fn store_uses_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = FileConsentProvider::with_path(dir.path().join("cli").join(CONSENT_FILE));
        p.store(Tier::Full).unwrap();
        let mode = fs::metadata(p.path().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn missing_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = FileConsentProvider::with_path(dir.path().join("none.json"));
        assert!(p.resolve().is_err());
    }

    #[test]
    fn malformed_or_unknown_values_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        let p = FileConsentProvider::with_path(&path);
        for bad in ["", "not json", "{}", "[]", r#"{"tier":"everything"}"#, r#"{"tier":3}"#, r#"{"tier":"#] {
            fs::write(&path, bad).unwrap();
            assert!(p.resolve().is_err(), "{bad:?} should error");
        }
    }

    #[test]
    fn parses_files_written_by_other_sdks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        let p = FileConsentProvider::with_path(&path);
        fs::write(&path, "{ \"other\": 1, \"tier\" : \"basic\" }\n").unwrap();
        assert_eq!(p.resolve().unwrap(), Tier::Basic);
        fs::write(&path, r#"{"tier":"opt-in"}"#).unwrap();
        assert_eq!(p.resolve().unwrap(), Tier::OptIn);
    }

    #[test]
    fn no_path_errors() {
        let p = FileConsentProvider { path: None };
        assert!(matches!(p.resolve(), Err(Error::NoConsentFile)));
        assert!(matches!(p.store(Tier::Basic), Err(Error::NoConsentFile)));
    }
}
