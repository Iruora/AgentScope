//! Verify commands (docs/FACTORY.md section 5.3): each runs in the worktree
//! through the system shell with a time limit, and its output tail goes into
//! the next try's context when it fails.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::VerifyCommand;

/// Lines of output kept for the next try.
pub const TAIL_LINES: usize = 200;

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_tail: String,
    pub seconds: f64,
}

fn shell(cmd: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    }
}

pub fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

pub fn run_check(cmd: &VerifyCommand, worktree: &Path) -> CheckResult {
    run_with_limit(
        cmd,
        worktree,
        Duration::from_secs(u64::from(cmd.timeout_minutes) * 60),
    )
}

pub fn run_with_limit(cmd: &VerifyCommand, worktree: &Path, limit: Duration) -> CheckResult {
    let start = Instant::now();
    let fail = |output: String, exit_code, timed_out| CheckResult {
        name: cmd.name.clone(),
        passed: false,
        exit_code,
        timed_out,
        output_tail: tail(&output, TAIL_LINES),
        seconds: start.elapsed().as_secs_f64(),
    };
    let mut command = shell(&cmd.run);
    crate::proc::own_group(&mut command);
    let child = command
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return fail(format!("could not start the shell: {e}"), None, false),
    };
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let out_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let err_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= limit => {
                timed_out = true;
                crate::proc::kill_tree(&mut child);
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let mut output = String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&err_t.join().unwrap_or_default()).into_owned();
    if !err.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&err);
    }
    let exit_code = status.and_then(|s| s.code());
    if timed_out {
        output.push_str(&format!("\n[stopped after {} s]", limit.as_secs()));
        return fail(output, exit_code, true);
    }
    CheckResult {
        name: cmd.name.clone(),
        passed: exit_code == Some(0),
        exit_code,
        timed_out: false,
        output_tail: tail(&output, TAIL_LINES),
        seconds: start.elapsed().as_secs_f64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(run: &str) -> VerifyCommand {
        VerifyCommand {
            name: "t".into(),
            run: run.into(),
            timeout_minutes: 1,
        }
    }

    #[test]
    fn pass_and_fail() {
        let dir = std::env::temp_dir();
        let ok = run_check(&cmd("echo hello"), &dir);
        assert!(ok.passed, "{ok:?}");
        assert!(ok.output_tail.contains("hello"));
        let bad = run_check(&cmd("exit 3"), &dir);
        assert!(!bad.passed);
        assert_eq!(bad.exit_code, Some(3));
    }

    #[cfg(unix)]
    #[test]
    fn time_limit_stops_a_check() {
        let r = run_with_limit(
            &cmd("sleep 5"),
            &std::env::temp_dir(),
            Duration::from_millis(300),
        );
        assert!(r.timed_out && !r.passed, "{r:?}");
        assert!(r.seconds < 4.0);
    }

    #[test]
    fn tail_keeps_the_end() {
        let text: String = (1..=300).map(|i| format!("line {i}\n")).collect();
        let t = tail(&text, 200);
        assert!(t.starts_with("line 101") && t.ends_with("line 300"));
    }
}
