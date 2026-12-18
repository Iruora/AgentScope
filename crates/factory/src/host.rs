//! Where a repo's pull or merge requests live: GitHub, or a GitLab server
//! (gitlab.com or self-managed). Worked out from the `origin` remote and
//! `code_host` in `factory.yml`.

use std::path::Path;
use std::process::Command;

use crate::config::{CodeHost, CodeHostKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    /// `owner/name` on github.com.
    Github { slug: String },
    /// A project on a GitLab server. `base` is `https://gitlab.example.com`,
    /// `project` the full path (`group/sub/name`).
    Gitlab { base: String, project: String },
}

impl Host {
    /// The host name logins are keyed by: `github.com`, `gitlab.example.com`.
    pub fn domain(&self) -> String {
        match self {
            Host::Github { .. } => "github.com".into(),
            Host::Gitlab { base, .. } => base
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .split('/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase(),
        }
    }

    /// "pull request" or "merge request", for messages.
    pub fn request_word(&self) -> &'static str {
        match self {
            Host::Github { .. } => "pull request",
            Host::Gitlab { .. } => "merge request",
        }
    }
}

/// `(host, path)` of a git remote URL, without `.git`:
/// `git@gitlab.acme.com:team/app.git` gives `("gitlab.acme.com", "team/app")`.
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
        .or_else(|| url.strip_prefix("git://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        // ssh://git@host:2222/path keeps only the host.
        let host = host.split(':').next()?;
        (host.to_string(), path.to_string())
    } else {
        // scp-like: user@host:path
        let (left, path) = url.split_once(':')?;
        if path.starts_with("//") {
            return None;
        }
        let host = left.rsplit('@').next()?;
        (host.to_string(), path.to_string())
    };
    let path = path.trim_matches('/').trim_end_matches(".git").to_string();
    (!host.is_empty() && path.contains('/')).then(|| (host.to_ascii_lowercase(), path))
}

/// The `origin` URL of a repo.
pub fn origin_url(repo: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The code host for `repo` under `code_host`, from its `origin`.
pub fn detect(repo: &Path, code_host: &CodeHost) -> Result<Host, String> {
    let url = origin_url(repo).ok_or("the repo has no origin remote")?;
    from_remote(&url, code_host)
}

pub fn from_remote(url: &str, code_host: &CodeHost) -> Result<Host, String> {
    let (host, path) =
        parse_remote(url).ok_or_else(|| format!("cannot read the origin remote {url}"))?;
    match code_host.kind {
        CodeHostKind::Github => {
            if host != "github.com" {
                return Err(
                    "the repo's origin is not on GitHub (set code_host.type: gitlab for GitLab)"
                        .into(),
                );
            }
            let mut parts = path.split('/');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(o), Some(n), None) => Ok(Host::Github {
                    slug: format!("{o}/{n}"),
                }),
                _ => Err(format!("cannot read a GitHub repo from {url}")),
            }
        }
        CodeHostKind::Gitlab => {
            let base = match &code_host.url {
                Some(u) => u.trim_end_matches('/').to_string(),
                None => format!("https://{host}"),
            };
            Ok(Host::Gitlab {
                base,
                project: path,
            })
        }
    }
}

/// The Merge Flow link for a GitLab merge request URL
/// (`https://host/group/app/-/merge_requests/12`), per docs/FACTORY.md 9.
pub fn mergeflow_link(review_url: &str) -> Option<String> {
    let rest = review_url
        .strip_prefix("https://")
        .or_else(|| review_url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let (project, iid) = path.split_once("/-/merge_requests/")?;
    let iid = iid.trim_end_matches('/').split(['/', '#', '?']).next()?;
    iid.parse::<u64>().ok()?;
    Some(format!("mergeflow://mr/{host}/{project}/{iid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> CodeHost {
        CodeHost::default()
    }

    fn lab(url: Option<&str>) -> CodeHost {
        CodeHost {
            kind: CodeHostKind::Gitlab,
            url: url.map(str::to_string),
            ..CodeHost::default()
        }
    }

    #[test]
    fn remotes_parse() {
        for (url, host, path) in [
            (
                "git@github.com:Iruora/AgentScope.git",
                "github.com",
                "Iruora/AgentScope",
            ),
            (
                "https://github.com/Iruora/AgentScope",
                "github.com",
                "Iruora/AgentScope",
            ),
            (
                "https://x-access-token:abc@github.com/Iruora/AgentScope.git/",
                "github.com",
                "Iruora/AgentScope",
            ),
            (
                "ssh://git@gitlab.acme.com:2222/team/sub/app.git",
                "gitlab.acme.com",
                "team/sub/app",
            ),
            ("git@GitLab.com:team/app.git", "gitlab.com", "team/app"),
        ] {
            assert_eq!(parse_remote(url), Some((host.into(), path.into())), "{url}");
        }
        assert_eq!(parse_remote("https://github.com/only"), None);
        assert_eq!(parse_remote("/local/path"), None);
    }

    #[test]
    fn hosts_follow_code_host() {
        assert_eq!(
            from_remote("git@github.com:a/b.git", &hub()).unwrap(),
            Host::Github { slug: "a/b".into() }
        );
        assert!(from_remote("git@gitlab.com:a/b.git", &hub())
            .unwrap_err()
            .contains("not on GitHub"));
        assert_eq!(
            from_remote("git@gitlab.acme.com:team/sub/app.git", &lab(None)).unwrap(),
            Host::Gitlab {
                base: "https://gitlab.acme.com".into(),
                project: "team/sub/app".into()
            }
        );
        let h = from_remote(
            "git@10.0.0.5:team/app.git",
            &lab(Some("https://gitlab.acme.com/")),
        )
        .unwrap();
        assert_eq!(h.domain(), "gitlab.acme.com");
    }

    #[test]
    fn mergeflow_links() {
        assert_eq!(
            mergeflow_link("https://gitlab.acme.com/team/sub/app/-/merge_requests/12").as_deref(),
            Some("mergeflow://mr/gitlab.acme.com/team/sub/app/12")
        );
        assert_eq!(mergeflow_link("https://github.com/a/b/pull/3"), None);
    }
}
