//! The `PATH` a loop's commands see.
//!
//! An app opened from the macOS Finder or Dock, or from a Linux desktop
//! launcher, does not get the `PATH` from the person's shell profile. It gets
//! a bare `/usr/bin:/bin:/usr/sbin:/sbin`, so `claude` in `~/.local/bin`,
//! `codex` from npm, `gh` from Homebrew and `cargo` from rustup are all
//! missing, and a loop fails with "No such file or directory".
//!
//! [`fix_process_path`] asks the login shell for its `PATH`, adds the folders
//! the usual installers use, and sets the result on this process, so the
//! harness, git, gh and every verify command find what a terminal would.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARK: &str = "__AGENTSCOPE_PATH__";
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);

/// Folders that installers put agent CLIs and dev tools in, under `home`.
fn home_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        // Claude Code's native installer, then its older local install.
        ".local/bin",
        ".claude/local",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
        ".cargo/bin",
        ".deno/bin",
        "Library/pnpm",
        ".local/share/pnpm",
        ".asdf/shims",
        ".local/share/mise/shims",
    ]
    .iter()
    .map(|d| home.join(d))
    .collect();
    // nvm: the newest installed Node.
    if let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node")) {
        let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        versions.sort_by_key(|p| node_version(p));
        if let Some(newest) = versions.pop() {
            dirs.push(newest.join("bin"));
        }
    }
    dirs
}

fn node_version(dir: &Path) -> Vec<u64> {
    dir.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

const SYSTEM_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
];

/// The `PATH` of the person's login shell, or `None` if it can't be read in
/// time (a profile that waits for input, a missing shell).
pub fn login_shell_path() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    // Interactive too, because many people set PATH in .zshrc or .bashrc.
    // The markers skip anything the profile prints.
    let script = format!("printf '%s%s%s' '{MARK}' \"$PATH\" '{MARK}'");
    let mut cmd = Command::new(&shell);
    crate::proc::own_group(&mut cmd);
    let mut child = cmd
        .args(["-i", "-l", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + SHELL_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                crate::proc::kill_tree(&mut child);
                let _ = child.wait();
                return None;
            }
        }
    }
    parse_marked(&reader.join().ok()?)
}

fn parse_marked(out: &str) -> Option<String> {
    let start = out.find(MARK)? + MARK.len();
    let len = out[start..].find(MARK)?;
    let path = out[start..start + len].trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// `shell` first (the person's own order), then `current`, then the usual
/// install folders that exist, without repeats.
pub fn merged(current: &str, shell: Option<&str>, home: Option<&Path>) -> OsString {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    };
    for p in shell.into_iter().flat_map(std::env::split_paths) {
        add(p);
    }
    for p in std::env::split_paths(current) {
        add(p);
    }
    let extra = home
        .map(home_dirs)
        .unwrap_or_default()
        .into_iter()
        .chain(SYSTEM_DIRS.iter().map(PathBuf::from));
    for p in extra.filter(|p| p.is_dir()) {
        add(p);
    }
    std::env::join_paths(out).unwrap_or_else(|_| current.into())
}

/// Sets this process's `PATH` to what a terminal would have. Does nothing on
/// Windows, where apps get the full `PATH`.
///
/// Call it first thing in `main`, before any thread starts: changing the
/// environment while another thread reads it is not safe.
pub fn fix_process_path() {
    if cfg!(windows) {
        return;
    }
    let current = std::env::var("PATH").unwrap_or_default();
    // Started from a terminal, PATH is already the shell's; skip the wait.
    let from_terminal = {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    };
    let shell = if from_terminal {
        None
    } else {
        login_shell_path()
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = merged(&current, shell.as_deref(), home.as_deref());
    std::env::set_var("PATH", path);
}

/// Where `program` would be found on `PATH`, if anywhere.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|e| e.to_ascii_lowercase())
            .chain([String::new()])
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter()
            .map(|e| dir.join(format!("{program}{e}")))
            .find(|c| c.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_path_between_markers() {
        let out = format!("welcome!\n{MARK}/a/bin:/usr/bin{MARK}");
        assert_eq!(parse_marked(&out).as_deref(), Some("/a/bin:/usr/bin"));
        assert_eq!(parse_marked("no markers"), None);
        assert_eq!(parse_marked(&format!("{MARK}{MARK}")), None);
    }

    #[cfg(unix)]
    #[test]
    fn merges_shell_first_then_existing_install_dirs() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
        std::fs::create_dir_all(home.path().join(".nvm/versions/node/v9.0.0/bin")).unwrap();
        std::fs::create_dir_all(home.path().join(".nvm/versions/node/v20.1.0/bin")).unwrap();
        let path = merged(
            "/usr/bin:/bin",
            Some("/custom/bin:/usr/bin"),
            Some(home.path()),
        );
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(dirs[0], PathBuf::from("/custom/bin"));
        assert_eq!(dirs[1], PathBuf::from("/usr/bin"));
        assert_eq!(dirs[2], PathBuf::from("/bin"));
        assert!(dirs.contains(&home.path().join(".local/bin")));
        assert!(dirs.contains(&home.path().join(".nvm/versions/node/v20.1.0/bin")));
        assert!(!dirs.contains(&home.path().join(".nvm/versions/node/v9.0.0/bin")));
        assert!(
            !dirs.contains(&home.path().join(".bun/bin")),
            "missing dirs are left out"
        );
        assert_eq!(
            dirs.iter().filter(|d| *d == Path::new("/usr/bin")).count(),
            1
        );
    }
}
