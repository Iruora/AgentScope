//! Runs a harness to the end of its turn, streaming its events, with a time
//! limit. Plain threads, no async runtime, so the CLI can use it as is.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::config::Harness;
use crate::harness::LaunchSpec;
use crate::stream::{parse_claude_line, parse_codex_line, LoopEvent};

#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// Stopped through `cancel` (a person pressed Stop).
    pub cancelled: bool,
    /// From the harness's own `Finished` event; false if it sent none.
    pub finished_ok: bool,
    pub error: Option<String>,
    pub cost_usd: f64,
    pub output_tokens: u64,
    pub last_message: Option<String>,
    /// The last lines the harness wrote to stderr.
    pub stderr_tail: String,
}

impl RunOutcome {
    pub fn ok(&self) -> bool {
        !self.timed_out && !self.cancelled && self.exit_code == Some(0) && self.finished_ok
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("could not start {program}: {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
    #[error(
        "could not find {program}. Check that `{program}` runs in a terminal, then restart \
         AgentScope. Looked in: {path}"
    )]
    NotFound { program: String, path: String },
    #[error("the loop's working folder is missing: {0}")]
    NoWorkingFolder(String),
}

fn spawn_error(spec: &LaunchSpec, source: std::io::Error) -> RunError {
    if source.kind() == std::io::ErrorKind::NotFound {
        if !spec.cwd.is_dir() {
            return RunError::NoWorkingFolder(spec.cwd.display().to_string());
        }
        if crate::path_env::find_on_path(&spec.program).is_none() {
            return RunError::NotFound {
                program: spec.program.clone(),
                path: std::env::var("PATH").unwrap_or_default(),
            };
        }
    }
    RunError::Spawn {
        program: spec.program.clone(),
        source,
    }
}

const STDERR_TAIL_BYTES: usize = 8 * 1024;

pub fn run(
    spec: &LaunchSpec,
    limit: Duration,
    cancel: Option<&AtomicBool>,
    mut on_event: impl FnMut(&LoopEvent),
) -> Result<RunOutcome, RunError> {
    let mut command = Command::new(&spec.program);
    crate::proc::own_group(&mut command);
    let mut child = command
        .args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| spawn_error(spec, source))?;

    let mut stdin = child.stdin.take().expect("piped");
    let prompt = spec.stdin.clone();
    std::thread::spawn(move || {
        let _ = stdin.write_all(prompt.as_bytes());
    });
    let stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut stderr = child.stderr.take().expect("piped");
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        let start = buf.len().saturating_sub(STDERR_TAIL_BYTES);
        String::from_utf8_lossy(&buf[start..]).into_owned()
    });

    let parse = match spec.harness {
        Harness::ClaudeCode => parse_claude_line,
        Harness::Codex => parse_codex_line,
    };
    let mut out = RunOutcome {
        exit_code: None,
        timed_out: false,
        cancelled: false,
        finished_ok: false,
        error: None,
        cost_usd: 0.0,
        output_tokens: 0,
        last_message: None,
        stderr_tail: String::new(),
    };
    let mut handle = |line: &str, out: &mut RunOutcome| {
        for ev in parse(line) {
            match &ev {
                LoopEvent::Message { text } => out.last_message = Some(text.clone()),
                LoopEvent::Usage {
                    output_tokens,
                    cost_usd,
                    ..
                } => {
                    out.output_tokens += output_tokens;
                    out.cost_usd += cost_usd.unwrap_or(0.0);
                }
                LoopEvent::Finished { ok, error } => {
                    out.finished_ok = *ok;
                    out.error = error.clone();
                }
                _ => {}
            }
            on_event(&ev);
        }
    };

    let deadline = Instant::now() + limit;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => handle(&line, &mut out),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            out.cancelled = true;
            crate::proc::kill_tree(&mut child);
            break;
        }
        if Instant::now() >= deadline {
            out.timed_out = true;
            crate::proc::kill_tree(&mut child);
            break;
        }
    }
    let status = child.wait().ok();
    while let Ok(line) = rx.try_recv() {
        handle(&line, &mut out);
    }
    out.exit_code = status.and_then(|s| s.code());
    out.stderr_tail = err_thread.join().unwrap_or_default();
    if let Some(f) = &spec.last_message_file {
        if let Ok(text) = std::fs::read_to_string(f) {
            out.last_message = Some(text.trim().to_string())
                .filter(|t| !t.is_empty())
                .or(out.last_message);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, cwd: &std::path::Path) -> LaunchSpec {
        LaunchSpec {
            harness: Harness::ClaudeCode,
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.to_path_buf(),
            stdin: String::new(),
            last_message_file: None,
            env: Vec::new(),
        }
    }

    #[test]
    fn a_missing_harness_says_where_it_looked() {
        let dir = tempfile::tempdir().unwrap();
        let err = run(
            &spec("agentscope-no-such-harness", dir.path()),
            Duration::from_secs(5),
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, RunError::NotFound { .. }), "{err}");
        let msg = err.to_string();
        assert!(
            msg.contains("could not find agentscope-no-such-harness"),
            "{msg}"
        );
        assert!(msg.contains("Looked in:"), "{msg}");
    }

    #[test]
    fn a_missing_worktree_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let err = run(
            &spec("agentscope-no-such-harness", &gone),
            Duration::from_secs(5),
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, RunError::NoWorkingFolder(_)), "{err}");
    }
}
