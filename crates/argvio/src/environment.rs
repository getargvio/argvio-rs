//! Detects the environment a CLI runs in: shell, terminal emulator, whether
//! stdout is a terminal, and the Rust toolchain. For the session start event.
//!
//! The mapping tables below are the privacy control: every string that leaves
//! the process comes out of one of them (or is a fixed name), never from an
//! environment variable's raw value, so a spoofed or garbage variable can at
//! worst land in `"other"`. Detection is local and read-only: environment
//! variables and one terminal check, no subprocesses.

use std::io::IsTerminal;

use opentelemetry::KeyValue;

use crate::taxonomy::{ATTR_RUNTIME_NAME, ATTR_RUNTIME_VERSION, ATTR_SHELL, ATTR_STDOUT_IS_TTY, ATTR_TERMINAL};

/// Shell name: bash.
pub const SHELL_BASH: &str = "bash";
/// Shell name: zsh.
pub const SHELL_ZSH: &str = "zsh";
/// Shell name: fish.
pub const SHELL_FISH: &str = "fish";
/// Shell name: sh.
pub const SHELL_SH: &str = "sh";
/// Shell name: dash.
pub const SHELL_DASH: &str = "dash";
/// Shell name: ksh.
pub const SHELL_KSH: &str = "ksh";
/// Shell name: tcsh.
pub const SHELL_TCSH: &str = "tcsh";
/// Shell name: csh.
pub const SHELL_CSH: &str = "csh";
/// Shell name: Nushell.
pub const SHELL_NUSHELL: &str = "nushell";
/// Shell name: Elvish.
pub const SHELL_ELVISH: &str = "elvish";
/// Shell name: xonsh.
pub const SHELL_XONSH: &str = "xonsh";
/// Shell name: PowerShell.
pub const SHELL_POWERSHELL: &str = "powershell";
/// Shell name: cmd.exe.
pub const SHELL_CMD: &str = "cmd";
/// Shell name: anything unrecognised.
pub const SHELL_OTHER: &str = "other";

/// Terminal name: Apple Terminal.
pub const TERMINAL_APPLE_TERMINAL: &str = "apple_terminal";
/// Terminal name: iTerm2.
pub const TERMINAL_ITERM2: &str = "iterm2";
/// Terminal name: VS Code's integrated terminal.
pub const TERMINAL_VSCODE: &str = "vscode";
/// Terminal name: Windows Terminal.
pub const TERMINAL_WINDOWS_TERMINAL: &str = "windows_terminal";
/// Terminal name: WezTerm.
pub const TERMINAL_WEZTERM: &str = "wezterm";
/// Terminal name: kitty.
pub const TERMINAL_KITTY: &str = "kitty";
/// Terminal name: Alacritty.
pub const TERMINAL_ALACRITTY: &str = "alacritty";
/// Terminal name: Ghostty.
pub const TERMINAL_GHOSTTY: &str = "ghostty";
/// Terminal name: Hyper.
pub const TERMINAL_HYPER: &str = "hyper";
/// Terminal name: Warp.
pub const TERMINAL_WARP: &str = "warp";
/// Terminal name: Konsole.
pub const TERMINAL_KONSOLE: &str = "konsole";
/// Terminal name: GNOME Terminal, Tilix and other VTE-based terminals.
pub const TERMINAL_VTE: &str = "vte";
/// Terminal name: a JetBrains IDE terminal.
pub const TERMINAL_JETBRAINS: &str = "jetbrains";
/// Terminal name: tmux.
pub const TERMINAL_TMUX: &str = "tmux";
/// Terminal name: GNU screen.
pub const TERMINAL_SCREEN: &str = "screen";
/// Terminal name: a marker is present but not recognised.
pub const TERMINAL_OTHER: &str = "other";
/// Terminal name: nothing identifies the terminal.
pub const TERMINAL_UNKNOWN: &str = "unknown";

/// The name reported for a lower-cased shell executable name, without any
/// directory or `.exe`.
fn known_shell(name: &str) -> Option<&'static str> {
    Some(match name {
        "bash" => SHELL_BASH,
        "zsh" => SHELL_ZSH,
        "fish" => SHELL_FISH,
        "sh" => SHELL_SH,
        "dash" => SHELL_DASH,
        "ksh" | "ksh93" | "mksh" => SHELL_KSH,
        "tcsh" => SHELL_TCSH,
        "csh" => SHELL_CSH,
        "nu" => SHELL_NUSHELL,
        "elvish" => SHELL_ELVISH,
        "xonsh" => SHELL_XONSH,
        "pwsh" | "powershell" => SHELL_POWERSHELL,
        "cmd" => SHELL_CMD,
        _ => return None,
    })
}

/// Environment variables a terminal emulator sets for itself. Only their
/// presence is read, never their value. Checked first, in order, because they
/// survive a multiplexer, which overrides `TERM_PROGRAM`. Specific emulators
/// come before `VTE_VERSION`, which several of them share with their VTE base.
const TERMINAL_MARKERS: &[(&str, &str)] = &[
    ("WT_SESSION", TERMINAL_WINDOWS_TERMINAL),
    ("KITTY_WINDOW_ID", TERMINAL_KITTY),
    ("ALACRITTY_SOCKET", TERMINAL_ALACRITTY),
    ("ALACRITTY_LOG", TERMINAL_ALACRITTY),
    ("ALACRITTY_WINDOW_ID", TERMINAL_ALACRITTY),
    ("WEZTERM_PANE", TERMINAL_WEZTERM),
    ("WEZTERM_EXECUTABLE", TERMINAL_WEZTERM),
    ("GHOSTTY_RESOURCES_DIR", TERMINAL_GHOSTTY),
    ("ITERM_SESSION_ID", TERMINAL_ITERM2),
    ("KONSOLE_VERSION", TERMINAL_KONSOLE),
    ("VTE_VERSION", TERMINAL_VTE),
];

/// The name reported for a lower-cased `TERM_PROGRAM` value.
fn known_term_program(program: &str) -> Option<&'static str> {
    Some(match program {
        "apple_terminal" => TERMINAL_APPLE_TERMINAL,
        "iterm.app" => TERMINAL_ITERM2,
        "vscode" => TERMINAL_VSCODE,
        "wezterm" => TERMINAL_WEZTERM,
        "kitty" => TERMINAL_KITTY,
        "alacritty" => TERMINAL_ALACRITTY,
        "ghostty" => TERMINAL_GHOSTTY,
        "hyper" => TERMINAL_HYPER,
        "warpterminal" => TERMINAL_WARP,
        "tmux" => TERMINAL_TMUX,
        _ => return None,
    })
}

/// The user's shell as a name from the fixed vocabulary, `None` when it can't
/// be determined. `getenv` returns `""` for an unset variable.
///
/// `$SHELL` decides wherever it is set, which includes Git Bash and MSYS on
/// Windows. Otherwise, on Windows only, it falls back to heuristics:
/// PowerShell prepends a per-user `Documents\PowerShell` entry to
/// `PSModulePath` that cmd doesn't have, and `ComSpec` points at the command
/// interpreter. Both are best-effort: a cmd.exe started from PowerShell
/// inherits `PSModulePath` and reads as PowerShell.
pub(crate) fn detect_shell(getenv: &dyn Fn(&str) -> String, os: &str) -> Option<&'static str> {
    let sh = getenv("SHELL");
    if !sh.is_empty() {
        return Some(shell_name(&sh));
    }
    if os != "windows" {
        return None;
    }
    if has_powershell_user_module_path(&getenv("PSModulePath")) {
        return Some(SHELL_POWERSHELL);
    }
    if !getenv("ComSpec").is_empty() {
        return Some(SHELL_CMD);
    }
    None
}

/// Maps a shell path (either separator) to its vocabulary name or
/// [`SHELL_OTHER`]. The path itself is never returned.
fn shell_name(path: &str) -> &'static str {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let base = base.to_lowercase();
    let base = base.strip_prefix('-').unwrap_or(&base); // "-bash": a login shell
    let base = base.strip_suffix(".exe").unwrap_or(base);
    known_shell(base).unwrap_or(SHELL_OTHER)
}

fn has_powershell_user_module_path(ps_module_path: &str) -> bool {
    ps_module_path.split(';').any(|entry| {
        let entry = entry.to_lowercase().replace('/', "\\");
        entry.ends_with("\\documents\\powershell\\modules")
            || entry.ends_with("\\documents\\windowspowershell\\modules")
    })
}

/// The terminal emulator as a name from the fixed vocabulary:
/// [`TERMINAL_OTHER`] when a marker is present but not recognised,
/// [`TERMINAL_UNKNOWN`] when there is none. Never an environment value.
pub(crate) fn detect_terminal(getenv: &dyn Fn(&str) -> String) -> &'static str {
    for (env, name) in TERMINAL_MARKERS {
        if !getenv(env).is_empty() {
            return name;
        }
    }
    if getenv("TERMINAL_EMULATOR").starts_with("JetBrains") {
        return TERMINAL_JETBRAINS;
    }
    let program = getenv("TERM_PROGRAM");
    if let Some(name) = known_term_program(&program.to_lowercase()) {
        return name;
    }
    // A multiplexer is only the answer when nothing names the terminal
    // underneath it.
    if !getenv("TMUX").is_empty() {
        return TERMINAL_TMUX;
    }
    if !getenv("STY").is_empty() {
        return TERMINAL_SCREEN;
    }
    if !program.is_empty() {
        return TERMINAL_OTHER;
    }
    TERMINAL_UNKNOWN
}

/// The server's `max_length` for `cli.runtime.version`.
const MAX_RUNTIME_VERSION_LENGTH: usize = 32;

/// Extracts the release from a `rustc --version` release field: `"1.88.0"`
/// stays, and build suffixes (`"1.90.0-nightly"`, `"1.88.0+build"`) are
/// dropped. `None` for anything that isn't a plain release version.
pub(crate) fn runtime_version(v: &str) -> Option<String> {
    let v = v.split([' ', '-', '+']).next().unwrap_or("");
    let first = v.chars().next()?;
    if v.len() > MAX_RUNTIME_VERSION_LENGTH || !first.is_ascii_digit() {
        return None;
    }
    if !v.chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || c == '.') {
        return None;
    }
    Some(v.to_string())
}

/// Reports whether stdout is a terminal. `std::io::IsTerminal` already rules
/// out `/dev/null` and pipes.
fn stdout_is_terminal() -> Option<bool> {
    Some(std::io::stdout().is_terminal())
}

/// The environment attributes for the session start event: shell, terminal,
/// stdout TTY and runtime. An attribute that can't be determined is left out.
pub(crate) fn read_session_environment() -> Vec<KeyValue> {
    let getenv = |name: &str| std::env::var(name).unwrap_or_default();
    session_environment(&getenv, std::env::consts::OS, env!("ARGVIO_RUSTC_VERSION"), &stdout_is_terminal)
}

pub(crate) fn session_environment(
    getenv: &dyn Fn(&str) -> String,
    os: &str,
    rustc_version: &str,
    stdout_tty: &dyn Fn() -> Option<bool>,
) -> Vec<KeyValue> {
    let mut attrs = Vec::new();
    if let Some(shell) = detect_shell(getenv, os) {
        attrs.push(KeyValue::new(ATTR_SHELL, shell));
    }
    attrs.push(KeyValue::new(ATTR_TERMINAL, detect_terminal(getenv)));
    if let Some(is_tty) = stdout_tty() {
        attrs.push(KeyValue::new(ATTR_STDOUT_IS_TTY, is_tty));
    }
    attrs.push(KeyValue::new(ATTR_RUNTIME_NAME, "rust"));
    if let Some(v) = runtime_version(rustc_version) {
        attrs.push(KeyValue::new(ATTR_RUNTIME_VERSION, v));
    }
    attrs
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> String {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        move |k: &str| m.get(k).cloned().unwrap_or_default()
    }

    #[test]
    fn shell_from_path() {
        for (path, want) in [
            ("/bin/bash", SHELL_BASH),
            ("/usr/local/bin/zsh", SHELL_ZSH),
            ("/usr/bin/fish", SHELL_FISH),
            ("-bash", SHELL_BASH),
            ("C:\\Program Files\\PowerShell\\7\\pwsh.exe", SHELL_POWERSHELL),
            ("/usr/bin/nu", SHELL_NUSHELL),
            ("/opt/ksh93", SHELL_KSH),
            ("/home/me/bin/my-secret-shell", SHELL_OTHER),
        ] {
            assert_eq!(detect_shell(&env(&[("SHELL", path)]), "linux"), Some(want), "{path}");
        }
    }

    #[test]
    fn shell_never_echoes_the_path() {
        let got = detect_shell(&env(&[("SHELL", "/home/alice/secret/sh-custom")]), "linux");
        assert_eq!(got, Some(SHELL_OTHER));
    }

    #[test]
    fn shell_unset() {
        assert_eq!(detect_shell(&env(&[]), "linux"), None);
        assert_eq!(detect_shell(&env(&[]), "macos"), None);
    }

    #[test]
    fn windows_shell_heuristics() {
        let ps = env(&[("PSModulePath", "C:\\Users\\a\\Documents\\PowerShell\\Modules;C:\\x")]);
        assert_eq!(detect_shell(&ps, "windows"), Some(SHELL_POWERSHELL));
        let cmd = env(&[("ComSpec", "C:\\Windows\\system32\\cmd.exe")]);
        assert_eq!(detect_shell(&cmd, "windows"), Some(SHELL_CMD));
        assert_eq!(detect_shell(&env(&[]), "windows"), None);
        // $SHELL (Git Bash) wins on Windows too.
        let bash = env(&[("SHELL", "/usr/bin/bash"), ("ComSpec", "cmd.exe")]);
        assert_eq!(detect_shell(&bash, "windows"), Some(SHELL_BASH));
    }

    #[test]
    fn terminal_markers_beat_term_program() {
        let e = env(&[("KITTY_WINDOW_ID", "1"), ("TERM_PROGRAM", "tmux"), ("TMUX", "/tmp/tmux-1")]);
        assert_eq!(detect_terminal(&e), TERMINAL_KITTY);
    }

    #[test]
    fn terminal_specific_emulator_beats_vte() {
        let e = env(&[("VTE_VERSION", "7000"), ("KONSOLE_VERSION", "230800")]);
        assert_eq!(detect_terminal(&e), TERMINAL_KONSOLE);
        assert_eq!(detect_terminal(&env(&[("VTE_VERSION", "7000")])), TERMINAL_VTE);
    }

    #[test]
    fn terminal_from_term_program() {
        assert_eq!(detect_terminal(&env(&[("TERM_PROGRAM", "Apple_Terminal")])), TERMINAL_APPLE_TERMINAL);
        assert_eq!(detect_terminal(&env(&[("TERM_PROGRAM", "iTerm.app")])), TERMINAL_ITERM2);
        assert_eq!(detect_terminal(&env(&[("TERM_PROGRAM", "vscode")])), TERMINAL_VSCODE);
        assert_eq!(detect_terminal(&env(&[("TERMINAL_EMULATOR", "JetBrains-JediTerm")])), TERMINAL_JETBRAINS);
    }

    #[test]
    fn multiplexer_only_when_nothing_else_names_the_terminal() {
        assert_eq!(detect_terminal(&env(&[("TMUX", "/tmp/x")])), TERMINAL_TMUX);
        assert_eq!(detect_terminal(&env(&[("STY", "1.pts")])), TERMINAL_SCREEN);
        let e = env(&[("TMUX", "/tmp/x"), ("TERM_PROGRAM", "WezTerm")]);
        assert_eq!(detect_terminal(&e), TERMINAL_WEZTERM);
    }

    #[test]
    fn terminal_other_and_unknown_never_echo_values() {
        assert_eq!(detect_terminal(&env(&[("TERM_PROGRAM", "my-private-term")])), TERMINAL_OTHER);
        assert_eq!(detect_terminal(&env(&[])), TERMINAL_UNKNOWN);
    }

    #[test]
    fn runtime_versions() {
        assert_eq!(runtime_version("1.88.0").as_deref(), Some("1.88.0"));
        assert_eq!(runtime_version("1.90.0-nightly").as_deref(), Some("1.90.0"));
        assert_eq!(runtime_version("1.88.0+build").as_deref(), Some("1.88.0"));
        assert_eq!(runtime_version("1.89.0-beta.1").as_deref(), Some("1.89.0"));
        assert_eq!(runtime_version(""), None);
        assert_eq!(runtime_version("devel"), None);
        assert_eq!(runtime_version("1.2.3/../etc"), None);
        assert_eq!(runtime_version(&"1".repeat(40)), None);
    }

    #[test]
    fn session_environment_attrs() {
        let e = env(&[("SHELL", "/bin/zsh"), ("TERM_PROGRAM", "ghostty")]);
        let attrs = session_environment(&e, "linux", "1.88.0", &|| Some(true));
        let get = |k: &str| attrs.iter().find(|kv| kv.key.as_str() == k).map(|kv| kv.value.to_string());
        assert_eq!(get(ATTR_SHELL).as_deref(), Some("zsh"));
        assert_eq!(get(ATTR_TERMINAL).as_deref(), Some("ghostty"));
        assert_eq!(get(ATTR_STDOUT_IS_TTY).as_deref(), Some("true"));
        assert_eq!(get(ATTR_RUNTIME_NAME).as_deref(), Some("rust"));
        assert_eq!(get(ATTR_RUNTIME_VERSION).as_deref(), Some("1.88.0"));
    }

    #[test]
    fn undetectable_attributes_are_omitted() {
        let attrs = session_environment(&env(&[]), "linux", "devel", &|| None);
        let keys: Vec<&str> = attrs.iter().map(|kv| kv.key.as_str()).collect();
        assert_eq!(keys, vec![ATTR_TERMINAL, ATTR_RUNTIME_NAME]);
    }
}
