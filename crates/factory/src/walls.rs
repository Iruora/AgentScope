//! A loop's walls (docs/FACTORY.md section 6): which paths it may change and
//! which commands it must never run.
//!
//! The harness gets the walls as permission flags before it starts
//! ([`crate::harness`]); these checks run again on what it actually did, so
//! a wall holds even where a harness flag cannot express it.

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};

use crate::config::Walls;

/// The risky command patterns the Approvals inbox already uses.
const RISKY_JSON: &str = include_str!("../../../apps/desktop/src/lib/risky-patterns.json");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub path: String,
    pub reason: &'static str,
}

pub struct PathRules {
    edit: GlobSet,
    deny: GlobSet,
}

fn set(globs: &[String]) -> Result<GlobSet, globset::Error> {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        b.add(Glob::new(g)?);
        // `.env*` should also catch `config/.env.local`: a bare file pattern
        // matches at any depth, as in .gitignore.
        if !g.contains('/') {
            b.add(Glob::new(&format!("**/{g}"))?);
        }
    }
    b.build()
}

impl PathRules {
    pub fn new(walls: &Walls) -> Result<Self, globset::Error> {
        Ok(PathRules {
            edit: set(&walls.edit)?,
            deny: set(&walls.effective_deny())?,
        })
    }

    /// The paths (repo-relative, `/`-separated) a loop was not allowed to change.
    pub fn violations<'a>(&self, changed: impl IntoIterator<Item = &'a str>) -> Vec<Violation> {
        changed
            .into_iter()
            .filter_map(|p| {
                let reason = if self.deny.is_match(p) {
                    "denied by walls.deny"
                } else if !self.edit.is_match(p) {
                    "outside walls.edit"
                } else {
                    return None;
                };
                Some(Violation {
                    path: p.to_string(),
                    reason,
                })
            })
            .collect()
    }
}

pub struct CommandRules {
    risky: Vec<Regex>,
    extra: Vec<String>,
}

impl CommandRules {
    pub fn new(walls: &Walls) -> Self {
        let v: serde_json::Value =
            serde_json::from_str(RISKY_JSON).expect("risky-patterns.json is JSON");
        let risky = v["patterns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str())
            .filter_map(|p| RegexBuilder::new(p).case_insensitive(true).build().ok())
            .collect();
        CommandRules {
            risky,
            extra: walls.deny_commands.clone(),
        }
    }

    /// Why `command` is outside the walls, if it is.
    pub fn check(&self, command: &str) -> Option<&'static str> {
        if self.risky.iter().any(|r| r.is_match(command)) {
            return Some("risky command");
        }
        if self
            .extra
            .iter()
            .any(|c| command.trim_start().starts_with(c.as_str()))
        {
            return Some("denied by walls.deny_commands");
        }
        if is_push(command) {
            return Some("only the factory pushes");
        }
        None
    }
}

fn is_push(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    words
        .windows(2)
        .any(|w| w[0].ends_with("git") && (w[1] == "push" || w[1] == "tag"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FactoryConfig;

    #[test]
    fn default_walls() {
        let c = FactoryConfig::careful();
        let r = PathRules::new(&c.walls).unwrap();
        let v = r.violations([
            "src/main.rs",
            ".env",
            "config/.env.local",
            "keys/server.pem",
            ".github/workflows/ci.yml",
            ".agentscope/factory.yml",
            ".agentscope/brain/lessons/a.md",
        ]);
        let bad: Vec<_> = v.iter().map(|v| v.path.as_str()).collect();
        assert_eq!(
            bad,
            [
                ".env",
                "config/.env.local",
                "keys/server.pem",
                ".github/workflows/ci.yml",
                ".agentscope/factory.yml"
            ]
        );
    }

    #[test]
    fn edit_globs_limit_where_a_loop_may_write() {
        let c = FactoryConfig::parse("version: 1\nwalls:\n  edit: [\"apps/desktop/src/**\"]\n")
            .unwrap();
        let v = PathRules::new(&c.walls)
            .unwrap()
            .violations(["apps/desktop/src/App.tsx", "Cargo.toml"]);
        assert_eq!(
            v,
            vec![Violation {
                path: "Cargo.toml".into(),
                reason: "outside walls.edit"
            }]
        );
    }

    #[test]
    fn commands() {
        let c =
            FactoryConfig::parse("version: 1\nwalls:\n  deny_commands: [\"docker\"]\n").unwrap();
        let r = CommandRules::new(&c.walls);
        assert_eq!(r.check("cargo test"), None);
        assert_eq!(r.check("rm -rf target"), Some("risky command"));
        assert_eq!(r.check("SUDO apt install x"), Some("risky command"));
        assert_eq!(
            r.check("docker run x"),
            Some("denied by walls.deny_commands")
        );
        assert_eq!(
            r.check("git push origin HEAD"),
            Some("only the factory pushes")
        );
        assert_eq!(
            r.check("/usr/bin/git tag v1"),
            Some("only the factory pushes")
        );
        assert_eq!(r.check("git status"), None);
    }
}
