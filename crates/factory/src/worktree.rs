//! Each loop works in its own git worktree on its own branch
//! (docs/FACTORY.md section 6). Uses the `git` CLI.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("could not run git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("git {args} failed: {stderr}")]
    Failed { args: String, stderr: String },
}

fn git(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `factory/<id>-<slug of title>`, at most 60 characters, git-safe.
pub fn branch_name(prefix: &str, key: &str, title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let key: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let mut name = format!("{prefix}{key}-{}", slug.trim_end_matches('-'));
    if name.len() > 60 {
        name.truncate(60);
    }
    name.trim_end_matches('-').to_string()
}

pub struct Worktree {
    pub repo: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
}

impl Worktree {
    /// Creates `branch` from `base` in a new worktree at `path`.
    pub fn create(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<Self, GitError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        git(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                &path.to_string_lossy(),
                base,
            ],
        )?;
        Ok(Worktree {
            repo: repo.into(),
            path: path.into(),
            branch: branch.into(),
            base: base.into(),
        })
    }

    /// Opens a worktree at `path` on `branch`, creating the branch from
    /// `base` when it does not exist yet (a requeued item keeps its branch
    /// and earlier work). A leftover worktree at `path` is removed first.
    pub fn open(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<Self, GitError> {
        if path.exists() {
            let _ = git(
                repo,
                &["worktree", "remove", "--force", &path.to_string_lossy()],
            );
            if path.exists() {
                std::fs::remove_dir_all(path)?;
            }
            git(repo, &["worktree", "prune"])?;
        }
        let exists = git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok();
        if !exists {
            return Self::create(repo, path, branch, base);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        git(repo, &["worktree", "add", &path.to_string_lossy(), branch])?;
        Ok(Worktree {
            repo: repo.into(),
            path: path.into(),
            branch: branch.into(),
            base: base.into(),
        })
    }

    /// Every path changed since `base`: committed, staged, unstaged and
    /// untracked, repo-relative with `/`, sorted, no duplicates.
    pub fn changed_files(&self) -> Result<Vec<String>, GitError> {
        let mut out: Vec<String> = git(
            &self.path,
            &["diff", "--name-only", &format!("{}...HEAD", self.base)],
        )?
        .lines()
        .map(str::to_string)
        .collect();
        for line in git(
            &self.path,
            &["status", "--porcelain", "--untracked-files=all", "-z"],
        )?
        .split('\0')
        {
            if line.len() > 3 {
                out.push(line[3..].to_string());
            }
        }
        out.retain(|p| !p.is_empty());
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Commits everything in the worktree, if anything changed. Returns
    /// whether a commit was made.
    pub fn commit_all(&self, message: &str) -> Result<bool, GitError> {
        git(&self.path, &["add", "-A"])?;
        if git(&self.path, &["status", "--porcelain"])?
            .trim()
            .is_empty()
        {
            return Ok(false);
        }
        git(
            &self.path,
            &[
                "-c",
                "user.name=AgentScope factory",
                "-c",
                "user.email=factory@agentscope.invalid",
                "commit",
                "-q",
                "-m",
                message,
            ],
        )?;
        Ok(true)
    }

    /// Removes the worktree directory. The branch stays.
    pub fn remove(self) -> Result<(), GitError> {
        git(
            &self.repo,
            &[
                "worktree",
                "remove",
                "--force",
                &self.path.to_string_lossy(),
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names() {
        assert_eq!(
            branch_name("factory/", "APP-12", "Fix: dates show in UTC!"),
            "factory/APP-12-fix-dates-show-in-utc"
        );
        let long = branch_name("factory/", "x", &"word ".repeat(30));
        assert!(long.len() <= 60 && !long.ends_with('-'));
        assert_eq!(branch_name("f/", "o/r#3", "ünïcode"), "f/or3-n-code");
    }
}
