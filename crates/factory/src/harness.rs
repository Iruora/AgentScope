//! How a loop starts its harness headless (docs/FACTORY.md section 5.2), with
//! the walls turned into the harness's own permission flags.
//!
//! The prompt always goes on stdin, never on the command line, so item text
//! from Jira or GitHub cannot become a flag and stays out of process lists.

use std::path::{Path, PathBuf};

use crate::config::{FactoryConfig, Harness};

/// Overrides for the harness binaries (custom installs, tests).
pub const CLAUDE_BIN_ENV: &str = "AGENTSCOPE_CLAUDE_BIN";
pub const CODEX_BIN_ENV: &str = "AGENTSCOPE_CODEX_BIN";

#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub harness: Harness,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub stdin: String,
    /// Codex writes its final message here (`-o`).
    pub last_message_file: Option<PathBuf>,
    /// Extra environment, such as the item id for the MCP server.
    pub env: Vec<(String, String)>,
}

/// Shell commands the harness may never run, as Claude Code `Bash(prefix:*)`
/// rules. The risky regex list is checked again on the command log
/// ([`crate::walls::CommandRules`]); these stop the common cases up front.
const DENIED_COMMAND_PREFIXES: &[&str] = &[
    "git push",
    "git tag",
    "git reset --hard",
    "git clean",
    "sudo",
    "rm -rf",
    "rm -fr",
    "npm publish",
    "cargo publish",
    "terraform apply",
    "terraform destroy",
    "kubectl delete",
];

pub fn launch(cfg: &FactoryConfig, harness: Harness, worktree: &Path, prompt: &str) -> LaunchSpec {
    match harness {
        Harness::ClaudeCode => claude_code(cfg, worktree, prompt),
        Harness::Codex => codex(cfg, worktree, prompt),
    }
}

fn bin(env: &str, default: &str) -> String {
    std::env::var(env)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

pub fn claude_code(cfg: &FactoryConfig, worktree: &Path, prompt: &str) -> LaunchSpec {
    let walls = &cfg.walls;
    let mut denied: Vec<String> = DENIED_COMMAND_PREFIXES
        .iter()
        .map(|c| c.to_string())
        .chain(walls.deny_commands.iter().cloned())
        .map(|c| format!("Bash({c}:*)"))
        .collect();
    for g in walls.effective_deny() {
        denied.push(format!("Edit({g})"));
        denied.push(format!("Write({g})"));
    }
    if !walls.allow_network {
        denied.extend(["WebFetch".into(), "WebSearch".into()]);
    }
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        // Edits are allowed inside the worktree; walls.edit and walls.deny
        // are checked on the diff after the turn.
        "--permission-mode",
        "acceptEdits",
        "--allowedTools",
        "Bash",
    ]
    .map(String::from)
    .to_vec();
    args.push("--disallowedTools".into());
    args.push(denied.join(","));
    if let Some(m) = &cfg.loops.model {
        args.extend(["--model".into(), m.clone()]);
    }
    LaunchSpec {
        harness: Harness::ClaudeCode,
        program: bin(CLAUDE_BIN_ENV, "claude"),
        args,
        cwd: worktree.to_path_buf(),
        stdin: prompt.to_string(),
        last_message_file: None,
        env: Vec::new(),
    }
}

pub fn codex(cfg: &FactoryConfig, worktree: &Path, prompt: &str) -> LaunchSpec {
    let last = worktree
        .join(".git")
        .with_file_name(".agentscope-last-message.txt");
    let mut args: Vec<String> = ["exec", "--json", "--sandbox", "workspace-write", "-c"]
        .map(String::from)
        .to_vec();
    args.push(format!(
        "sandbox_workspace_write.network_access={}",
        cfg.walls.allow_network
    ));
    args.push("-o".into());
    args.push(last.to_string_lossy().into_owned());
    if let Some(m) = &cfg.loops.model {
        args.extend(["--model".into(), m.clone()]);
    }
    // `-` reads the prompt from stdin.
    args.push("-".into());
    LaunchSpec {
        harness: Harness::Codex,
        program: bin(CODEX_BIN_ENV, "codex"),
        args,
        cwd: worktree.to_path_buf(),
        stdin: prompt.to_string(),
        last_message_file: Some(last),
        env: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg_after<'a>(s: &'a LaunchSpec, flag: &str) -> &'a str {
        let i = s
            .args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("{flag} missing"));
        &s.args[i + 1]
    }

    #[test]
    fn claude_code_gets_walls_as_flags() {
        let cfg = FactoryConfig::parse(
            "version: 1\nloops:\n  model: opus\nwalls:\n  allow_network: false\n  deny_commands: [docker]\n",
        )
        .unwrap();
        let s = claude_code(
            &cfg,
            Path::new("/wt/item"),
            "fix the bug; --dangerously-skip-permissions",
        );
        assert_eq!(
            &s.args[..5],
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode"
            ]
        );
        let denied = arg_after(&s, "--disallowedTools");
        for rule in [
            "Bash(git push:*)",
            "Bash(sudo:*)",
            "Bash(docker:*)",
            "Edit(.env*)",
            "Write(.github/workflows/**)",
            "WebFetch",
        ] {
            assert!(
                denied.split(',').any(|r| r == rule),
                "{rule} not in {denied}"
            );
        }
        assert_eq!(arg_after(&s, "--model"), "opus");
        assert!(
            !s.args.iter().any(|a| a.contains("fix the bug")),
            "prompt must not be an argument"
        );
        assert_eq!(s.stdin, "fix the bug; --dangerously-skip-permissions");
        assert_eq!(s.cwd, Path::new("/wt/item"));
    }

    #[test]
    fn codex_runs_sandboxed_with_prompt_on_stdin() {
        let cfg = FactoryConfig::careful();
        let s = codex(&cfg, Path::new("/wt/item"), "do it");
        assert_eq!(
            &s.args[..4],
            ["exec", "--json", "--sandbox", "workspace-write"]
        );
        assert_eq!(
            arg_after(&s, "-c"),
            "sandbox_workspace_write.network_access=true"
        );
        assert_eq!(s.args.last().map(String::as_str), Some("-"));
        assert!(!s.args.iter().any(|a| a == "--model"));
        assert_eq!(s.stdin, "do it");
        assert!(s.last_message_file.is_some());
    }
}
