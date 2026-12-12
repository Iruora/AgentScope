//! `.agentscope/factory.yml`, as specified by `docs/factory/factory.schema.json`.
//!
//! Every field has a default, so `version: 1` alone is a valid Careful
//! factory, and unknown keys are errors so a typo never widens a wall.
//! [`FactoryConfig::parse`] also checks the ranges the schema states.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("factory.yml is not valid YAML or has an unknown key: {0}")]
    Yaml(#[from] serde_yaml_ng::Error),
    #[error("factory.yml: version must be 1, found {0}")]
    Version(u32),
    #[error("factory.yml: {field} must be {rule}")]
    Range {
        field: &'static str,
        rule: &'static str,
    },
    #[error("factory.yml: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    Codex,
}

impl Harness {
    /// The harness that reviews work built by this one.
    pub fn other(self) -> Harness {
        match self {
            Harness::ClaudeCode => Harness::Codex,
            Harness::Codex => Harness::ClaudeCode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactoryConfig {
    pub version: u32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub queue: Queue,
    #[serde(default)]
    pub code_host: CodeHost,
    #[serde(default)]
    pub loops: Loops,
    #[serde(default)]
    pub walls: Walls,
    #[serde(default)]
    pub verify: Verify,
    #[serde(default)]
    pub review: Review,
    #[serde(default)]
    pub brain: Brain,
    #[serde(default)]
    pub budget: Budget,
    #[serde(default)]
    pub integrations: Integrations,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Queue {
    pub sources: Vec<Source>,
    pub priority_labels: Vec<String>,
    pub poll_minutes: u32,
}

impl Default for Queue {
    fn default() -> Self {
        Queue {
            sources: vec![Source::App],
            priority_labels: ["urgent", "critical", "high", "medium", "low"]
                .map(String::from)
                .to_vec(),
            poll_minutes: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    App,
    Github {
        #[serde(default = "factory_label")]
        label: String,
    },
    Gitlab {
        #[serde(default = "factory_label")]
        label: String,
    },
    Jira(JiraSource),
}

fn factory_label() -> String {
    "factory".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JiraSource {
    pub site: String,
    #[serde(default = "default_jql")]
    pub jql: String,
    #[serde(default)]
    pub acceptance_field: Option<String>,
    #[serde(default)]
    pub statuses: JiraStatuses,
    #[serde(default = "yes")]
    pub comment: bool,
}

fn default_jql() -> String {
    "labels = factory AND statusCategory != Done".into()
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct JiraStatuses {
    pub in_progress: String,
    pub in_review: String,
    pub done: String,
}

impl Default for JiraStatuses {
    fn default() -> Self {
        JiraStatuses {
            in_progress: "In Progress".into(),
            in_review: "In Review".into(),
            done: "Done".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeHostKind {
    #[default]
    Github,
    Gitlab,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CodeHost {
    #[serde(rename = "type")]
    pub kind: CodeHostKind,
    pub url: Option<String>,
    pub base_branch: String,
    pub branch_prefix: String,
    pub labels: Vec<String>,
    pub draft: bool,
}

impl Default for CodeHost {
    fn default() -> Self {
        CodeHost {
            kind: CodeHostKind::Github,
            url: None,
            base_branch: "main".into(),
            branch_prefix: "factory/".into(),
            labels: vec!["factory".into()],
            draft: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Loops {
    pub max_parallel: u32,
    pub harness: Harness,
    pub model: Option<String>,
    pub max_tries: u32,
    pub time_limit_minutes: u32,
    pub budget_usd_per_item: f64,
}

impl Default for Loops {
    fn default() -> Self {
        Loops {
            max_parallel: 1,
            harness: Harness::ClaudeCode,
            model: None,
            max_tries: 3,
            time_limit_minutes: 60,
            budget_usd_per_item: 5.0,
        }
    }
}

/// Paths no loop may ever change, whatever `walls.deny` says.
pub const BUILTIN_DENY: &[&str] = &[
    ".env*",
    "**/*.pem",
    "**/*.key",
    "**/id_rsa*",
    ".agentscope/factory.yml",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Walls {
    pub edit: Vec<String>,
    pub deny: Vec<String>,
    pub allow_network: bool,
    pub deny_commands: Vec<String>,
}

impl Default for Walls {
    fn default() -> Self {
        let mut deny: Vec<String> = BUILTIN_DENY.iter().map(|s| s.to_string()).collect();
        deny.insert(4, ".github/workflows/**".into());
        deny.insert(5, ".gitlab-ci.yml".into());
        Walls {
            edit: vec!["**".into()],
            deny,
            allow_network: true,
            deny_commands: Vec::new(),
        }
    }
}

impl Walls {
    /// `deny` plus the built-in secret patterns, without duplicates.
    pub fn effective_deny(&self) -> Vec<String> {
        let mut out = self.deny.clone();
        for p in BUILTIN_DENY {
            if !out.iter().any(|d| d == p) {
                out.push(p.to_string());
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyCommand {
    pub name: String,
    pub run: String,
    #[serde(default = "fifteen")]
    pub timeout_minutes: u32,
}

fn fifteen() -> u32 {
    15
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Acceptance {
    #[default]
    Agent,
    Off,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Verify {
    pub commands: Vec<VerifyCommand>,
    pub acceptance: Acceptance,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ReviewAgent {
    pub harness: Option<Harness>,
    pub model: Option<String>,
    pub enabled: bool,
}

impl Default for ReviewAgent {
    fn default() -> Self {
        ReviewAgent {
            harness: None,
            model: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HumanReview {
    #[default]
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendBackOn {
    #[default]
    Critical,
    Major,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    Merge,
    #[default]
    Squash,
    Rebase,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Review {
    pub agent: ReviewAgent,
    pub human: HumanReview,
    pub send_back_on: SendBackOn,
    pub merge_method: MergeMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DistillEvery {
    #[default]
    Week,
    TwoWeeks,
    Month,
    Never,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Distill {
    pub every: DistillEvery,
    pub targets: Vec<DistillTarget>,
}

impl Default for Distill {
    fn default() -> Self {
        Distill {
            every: DistillEvery::Week,
            targets: vec![DistillTarget::ClaudeMd, DistillTarget::AgentsMd],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistillTarget {
    #[serde(rename = "CLAUDE.md")]
    ClaudeMd,
    #[serde(rename = "AGENTS.md")]
    AgentsMd,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Brain {
    pub path: String,
    pub lessons_per_loop: u32,
    pub review_agent_lessons: bool,
    pub distill: Distill,
}

impl Default for Brain {
    fn default() -> Self {
        Brain {
            path: ".agentscope/brain".into(),
            lessons_per_loop: 5,
            review_agent_lessons: true,
            distill: Distill::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Budget {
    pub daily_usd: f64,
}

impl Default for Budget {
    fn default() -> Self {
        Budget { daily_usd: 20.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Integrations {
    pub mergeflow: MergeFlow,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MergeFlow {
    pub enabled: bool,
}

fn check(ok: bool, field: &'static str, rule: &'static str) -> Result<(), ConfigError> {
    if ok {
        Ok(())
    } else {
        Err(ConfigError::Range { field, rule })
    }
}

impl FactoryConfig {
    /// The Careful factory: what `version: 1` alone means.
    pub fn careful() -> Self {
        FactoryConfig::parse("version: 1").expect("the default factory is valid")
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let cfg: FactoryConfig = serde_yaml_ng::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// The ranges and rules `factory.schema.json` states beyond types.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != 1 {
            return Err(ConfigError::Version(self.version));
        }
        if let Some(name) = &self.name {
            check(name.chars().count() <= 80, "name", "at most 80 characters")?;
        }
        let q = &self.queue;
        check(
            !q.sources.is_empty(),
            "queue.sources",
            "a list with at least one source",
        )?;
        check(
            (1..=60).contains(&q.poll_minutes),
            "queue.poll_minutes",
            "between 1 and 60",
        )?;
        for s in &q.sources {
            if let Source::Jira(j) = s {
                check(
                    is_jira_cloud(&j.site),
                    "queue.sources[].site",
                    "a Jira Cloud URL like https://example.atlassian.net",
                )?;
            }
        }
        let h = &self.code_host;
        check(
            !h.branch_prefix.is_empty()
                && h.branch_prefix.ends_with('/')
                && h.branch_prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c)),
            "code_host.branch_prefix",
            "letters, digits, . _ - / and end with /",
        )?;
        if let Some(url) = &h.url {
            check(
                url.starts_with("https://") || url.starts_with("http://"),
                "code_host.url",
                "an http(s) URL",
            )?;
        }
        let l = &self.loops;
        check(
            (1..=8).contains(&l.max_parallel),
            "loops.max_parallel",
            "between 1 and 8",
        )?;
        check(
            (1..=10).contains(&l.max_tries),
            "loops.max_tries",
            "between 1 and 10",
        )?;
        check(
            (5..=330).contains(&l.time_limit_minutes),
            "loops.time_limit_minutes",
            "between 5 and 330",
        )?;
        check(
            l.budget_usd_per_item > 0.0 && l.budget_usd_per_item <= 500.0,
            "loops.budget_usd_per_item",
            "above 0 and at most 500",
        )?;
        for c in &self.verify.commands {
            check(
                (1..=120).contains(&c.timeout_minutes),
                "verify.commands[].timeout_minutes",
                "between 1 and 120",
            )?;
            if c.name.trim().is_empty() || c.run.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "verify.commands entries need a name and a run command".into(),
                ));
            }
        }
        check(
            self.brain.lessons_per_loop <= 20,
            "brain.lessons_per_loop",
            "between 0 and 20",
        )?;
        check(
            self.budget.daily_usd > 0.0 && self.budget.daily_usd <= 5000.0,
            "budget.daily_usd",
            "above 0 and at most 5000",
        )?;
        Ok(())
    }

    /// The harness that runs the automated review, if one is enabled.
    pub fn review_harness(&self) -> Option<Harness> {
        let a = &self.review.agent;
        a.enabled
            .then(|| a.harness.unwrap_or(self.loops.harness.other()))
    }
}

fn is_jira_cloud(site: &str) -> bool {
    let Some(rest) = site.strip_prefix("https://") else {
        return false;
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    match host.strip_suffix(".atlassian.net") {
        Some(sub) => {
            !sub.is_empty()
                && sub
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_alone_is_careful() {
        let c = FactoryConfig::careful();
        assert_eq!(c.queue.sources, vec![Source::App]);
        assert_eq!(c.loops.max_parallel, 1);
        assert_eq!(c.loops.max_tries, 3);
        assert_eq!(c.loops.budget_usd_per_item, 5.0);
        assert_eq!(c.budget.daily_usd, 20.0);
        assert_eq!(c.review_harness(), Some(Harness::Codex));
        assert!(c.walls.deny.iter().any(|d| d == ".github/workflows/**"));
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(matches!(
            FactoryConfig::parse("version: 1\nloops:\n  max_paralel: 2\n"),
            Err(ConfigError::Yaml(_))
        ));
        assert!(matches!(
            FactoryConfig::parse("version: 1\nwals: {}\n"),
            Err(ConfigError::Yaml(_))
        ));
    }

    #[test]
    fn ranges_are_checked() {
        let e = FactoryConfig::parse("version: 1\nloops:\n  max_parallel: 9\n").unwrap_err();
        assert!(e.to_string().contains("loops.max_parallel"), "{e}");
        assert!(FactoryConfig::parse("version: 2").is_err());
        assert!(FactoryConfig::parse("version: 1\nbudget:\n  daily_usd: 0\n").is_err());
        assert!(
            FactoryConfig::parse("version: 1\ncode_host:\n  branch_prefix: factory\n").is_err()
        );
    }

    #[test]
    fn jira_is_cloud_only() {
        let ok = "version: 1\nqueue:\n  sources:\n    - type: jira\n      site: https://acme-2.atlassian.net\n";
        let c = FactoryConfig::parse(ok).unwrap();
        let Source::Jira(j) = &c.queue.sources[0] else {
            panic!()
        };
        assert_eq!(j.jql, "labels = factory AND statusCategory != Done");
        assert_eq!(j.statuses.in_review, "In Review");
        for bad in [
            "https://jira.acme.com",
            "http://acme.atlassian.net",
            "https://.atlassian.net",
            "https://Acme.atlassian.net",
        ] {
            let y =
                format!("version: 1\nqueue:\n  sources:\n    - type: jira\n      site: {bad}\n");
            assert!(FactoryConfig::parse(&y).is_err(), "{bad}");
        }
    }

    #[test]
    fn user_deny_cannot_drop_secret_patterns() {
        let c = FactoryConfig::parse("version: 1\nwalls:\n  deny: [\"docs/**\"]\n").unwrap();
        let d = c.walls.effective_deny();
        assert!(d.contains(&"docs/**".to_string()));
        for p in BUILTIN_DENY {
            assert!(d.contains(&p.to_string()), "{p}");
        }
    }

    #[test]
    fn review_agent_can_be_off() {
        let c =
            FactoryConfig::parse("version: 1\nreview:\n  agent:\n    enabled: false\n").unwrap();
        assert_eq!(c.review_harness(), None);
    }
}
