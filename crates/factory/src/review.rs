//! The code host and source writes around the review gate (docs/FACTORY.md
//! sections 4 and 7): push the branch, open the pull request with the
//! factory block, merge on approve, comment on changes and rejects, and
//! move Jira issues along. Every call here is best effort for the source
//! (a missing Jira transition never blocks a loop) and reported for the
//! code host (a PR that cannot open leaves a note on the item).

use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::config::JiraSource;
use crate::host::Host;
use crate::item::{Item, SourceKind};
use crate::sources::{basic_auth, Http, JiraLogin};

/// A pull request the engine opened or found.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenedPr {
    pub number: u64,
    pub url: String,
}

/// What goes into a PR: everything but the slug and token.
pub struct PrRequest<'a> {
    pub head: &'a str,
    pub base: &'a str,
    pub title: String,
    pub body: String,
    pub draft: bool,
    pub labels: &'a [String],
}

fn gh_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Accept", "application/vnd.github+json".into()),
        ("X-GitHub-Api-Version", "2022-11-28".into()),
        ("Authorization", format!("Bearer {token}")),
    ]
}

/// Pushes `branch` to `origin` with the user's own git credentials. Never
/// forces and never prompts.
pub fn push_branch(repo: &Path, branch: &str) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["push", "--quiet", "origin"])
        .arg(format!("refs/heads/{branch}:refs/heads/{branch}"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("git push failed");
    Err(format!("could not push {branch}: {last}"))
}

/// Opens the PR, or returns the open one for `head` and refreshes its body.
pub fn github_open_pr(
    http: &dyn Http,
    token: &str,
    slug: &str,
    req: &PrRequest<'_>,
) -> Result<OpenedPr, String> {
    let h = gh_headers(token);
    let owner = slug.split('/').next().unwrap_or("");
    let existing = http.get(
        &format!(
            "https://api.github.com/repos/{slug}/pulls?state=open&head={}",
            encode(&format!("{owner}:{}", req.head))
        ),
        &h,
    )?;
    let pr = match existing.as_array().and_then(|a| a.first()) {
        Some(pr) => {
            let n = pr["number"].as_u64().unwrap_or(0);
            http.send(
                "PATCH",
                &format!("https://api.github.com/repos/{slug}/pulls/{n}"),
                &h,
                Some(&json!({ "title": req.title, "body": req.body })),
            )?
        }
        None => http.send(
            "POST",
            &format!("https://api.github.com/repos/{slug}/pulls"),
            &h,
            Some(&json!({
                "title": req.title,
                "head": req.head,
                "base": req.base,
                "body": req.body,
                "draft": req.draft,
            })),
        )?,
    };
    let opened = OpenedPr {
        number: pr["number"].as_u64().ok_or("GitHub sent no PR number")?,
        url: pr["html_url"].as_str().unwrap_or("").to_string(),
    };
    if !req.labels.is_empty() {
        // Labels are a nicety: a repo without them still gets its PR.
        let _ = http.send(
            "POST",
            &format!(
                "https://api.github.com/repos/{slug}/issues/{}/labels",
                opened.number
            ),
            &h,
            Some(&json!({ "labels": req.labels })),
        );
    }
    Ok(opened)
}

/// Squash-merges the PR.
pub fn github_merge(
    http: &dyn Http,
    token: &str,
    slug: &str,
    number: u64,
    title: &str,
) -> Result<(), String> {
    let r = http.send(
        "PUT",
        &format!("https://api.github.com/repos/{slug}/pulls/{number}/merge"),
        &gh_headers(token),
        Some(&json!({ "merge_method": "squash", "commit_title": format!("{title} (#{number})") })),
    )?;
    if r["merged"].as_bool() == Some(false) {
        return Err(r["message"]
            .as_str()
            .unwrap_or("GitHub did not merge it")
            .to_string());
    }
    Ok(())
}

pub fn github_comment(
    http: &dyn Http,
    token: &str,
    slug: &str,
    number: u64,
    body: &str,
) -> Result<(), String> {
    http.send(
        "POST",
        &format!("https://api.github.com/repos/{slug}/issues/{number}/comments"),
        &gh_headers(token),
        Some(&json!({ "body": body })),
    )
    .map(|_| ())
}

pub fn github_close_pr(
    http: &dyn Http,
    token: &str,
    slug: &str,
    number: u64,
) -> Result<(), String> {
    http.send(
        "PATCH",
        &format!("https://api.github.com/repos/{slug}/pulls/{number}"),
        &gh_headers(token),
        Some(&json!({ "state": "closed" })),
    )
    .map(|_| ())
}

fn gl_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Accept", "application/json".into()),
        ("PRIVATE-TOKEN", token.to_string()),
    ]
}

fn gl_mrs(base: &str, project: &str) -> String {
    format!(
        "{}/api/v4/projects/{}/merge_requests",
        base.trim_end_matches('/'),
        encode(project)
    )
}

/// Opens the merge request, or returns the open one for `head` and
/// refreshes its title and description. A draft gets GitLab's `Draft:`
/// title prefix.
pub fn gitlab_open_mr(
    http: &dyn Http,
    token: &str,
    base: &str,
    project: &str,
    req: &PrRequest<'_>,
) -> Result<OpenedPr, String> {
    let h = gl_headers(token);
    let mrs = gl_mrs(base, project);
    let title = if req.draft {
        format!("Draft: {}", req.title)
    } else {
        req.title.clone()
    };
    let existing = http.get(
        &format!("{mrs}?state=opened&source_branch={}", encode(req.head)),
        &h,
    )?;
    let mr = match existing.as_array().and_then(|a| a.first()) {
        Some(mr) => {
            let iid = mr["iid"].as_u64().unwrap_or(0);
            http.send(
                "PUT",
                &format!("{mrs}/{iid}"),
                &h,
                Some(&json!({ "title": title, "description": req.body })),
            )?
        }
        None => http.send(
            "POST",
            &mrs,
            &h,
            Some(&json!({
                "source_branch": req.head,
                "target_branch": req.base,
                "title": title,
                "description": req.body,
                "labels": req.labels.join(","),
                "remove_source_branch": true,
            })),
        )?,
    };
    Ok(OpenedPr {
        number: mr["iid"]
            .as_u64()
            .ok_or("GitLab sent no merge request number")?,
        url: mr["web_url"].as_str().unwrap_or("").to_string(),
    })
}

/// Squash-merges the merge request.
pub fn gitlab_merge(
    http: &dyn Http,
    token: &str,
    base: &str,
    project: &str,
    iid: u64,
    title: &str,
) -> Result<(), String> {
    let r = http.send(
        "PUT",
        &format!("{}/{iid}/merge", gl_mrs(base, project)),
        &gl_headers(token),
        Some(&json!({ "squash": true, "squash_commit_message": format!("{title} (!{iid})") })),
    )?;
    match r["state"].as_str() {
        Some("merged") | None => Ok(()),
        Some(other) => Err(format!("GitLab left the merge request {other}")),
    }
}

pub fn gitlab_note(
    http: &dyn Http,
    token: &str,
    base: &str,
    project: &str,
    iid: u64,
    body: &str,
) -> Result<(), String> {
    http.send(
        "POST",
        &format!("{}/{iid}/notes", gl_mrs(base, project)),
        &gl_headers(token),
        Some(&json!({ "body": body })),
    )
    .map(|_| ())
}

pub fn gitlab_close_mr(
    http: &dyn Http,
    token: &str,
    base: &str,
    project: &str,
    iid: u64,
) -> Result<(), String> {
    http.send(
        "PUT",
        &format!("{}/{iid}", gl_mrs(base, project)),
        &gl_headers(token),
        Some(&json!({ "state_event": "close" })),
    )
    .map(|_| ())
}

/// Opens or refreshes the review on whichever host the repo lives on.
pub fn open_request(
    http: &dyn Http,
    host: &Host,
    token: &str,
    req: &PrRequest<'_>,
) -> Result<OpenedPr, String> {
    match host {
        Host::Github { slug } => github_open_pr(http, token, slug, req),
        Host::Gitlab { base, project } => gitlab_open_mr(http, token, base, project, req),
    }
}

pub fn merge_request(
    http: &dyn Http,
    host: &Host,
    token: &str,
    number: u64,
    title: &str,
) -> Result<(), String> {
    match host {
        Host::Github { slug } => github_merge(http, token, slug, number, title),
        Host::Gitlab { base, project } => gitlab_merge(http, token, base, project, number, title),
    }
}

pub fn comment_request(
    http: &dyn Http,
    host: &Host,
    token: &str,
    number: u64,
    body: &str,
) -> Result<(), String> {
    match host {
        Host::Github { slug } => github_comment(http, token, slug, number, body),
        Host::Gitlab { base, project } => gitlab_note(http, token, base, project, number, body),
    }
}

pub fn close_request(http: &dyn Http, host: &Host, token: &str, number: u64) -> Result<(), String> {
    match host {
        Host::Github { slug } => github_close_pr(http, token, slug, number),
        Host::Gitlab { base, project } => gitlab_close_mr(http, token, base, project, number),
    }
}

/// The path issues are closed against: `owner/name` or the GitLab project.
pub fn host_path(host: &Host) -> &str {
    match host {
        Host::Github { slug } => slug,
        Host::Gitlab { project, .. } => project,
    }
}

/// The PR or MR number at the end of its URL
/// (`.../pull/12`, `.../-/merge_requests/12`).
pub fn pr_number(url: &str) -> Option<u64> {
    url.trim_end_matches('/').rsplit('/').next()?.parse().ok()
}

fn jira_headers(login: &JiraLogin) -> Vec<(&'static str, String)> {
    vec![
        ("Accept", "application/json".into()),
        ("Authorization", basic_auth(&login.email, &login.token)),
    ]
}

/// Moves a Jira issue to the status named `to` (matching the transition's
/// target status or its own name). `Ok(false)` when the workflow has no
/// such transition from where the issue is.
pub fn jira_transition(
    http: &dyn Http,
    login: &JiraLogin,
    src: &JiraSource,
    key: &str,
    to: &str,
) -> Result<bool, String> {
    let site = src.site.trim_end_matches('/');
    let h = jira_headers(login);
    let list = http.get(&format!("{site}/rest/api/3/issue/{key}/transitions"), &h)?;
    let want = to.trim().to_ascii_lowercase();
    let found = list["transitions"].as_array().and_then(|ts| {
        ts.iter().find(|t| {
            t["to"]["name"].as_str().map(str::to_ascii_lowercase) == Some(want.clone())
                || t["name"].as_str().map(str::to_ascii_lowercase) == Some(want.clone())
        })
    });
    let Some(t) = found else { return Ok(false) };
    http.send(
        "POST",
        &format!("{site}/rest/api/3/issue/{key}/transitions"),
        &h,
        Some(&json!({ "transition": { "id": t["id"] } })),
    )?;
    Ok(true)
}

/// Adds a comment, as Atlassian Document Format paragraphs. A line that is
/// a URL becomes a link.
pub fn jira_comment(
    http: &dyn Http,
    login: &JiraLogin,
    src: &JiraSource,
    key: &str,
    text: &str,
) -> Result<(), String> {
    let site = src.site.trim_end_matches('/');
    let paragraphs: Vec<Value> = text
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let content: Vec<Value> = p
                .split_whitespace()
                .enumerate()
                .flat_map(|(i, w)| {
                    let mut v = Vec::new();
                    if i > 0 {
                        v.push(json!({ "type": "text", "text": " " }));
                    }
                    if w.starts_with("https://") {
                        v.push(json!({ "type": "text", "text": w, "marks": [{ "type": "link", "attrs": { "href": w } }] }));
                    } else {
                        v.push(json!({ "type": "text", "text": w }));
                    }
                    v
                })
                .collect();
            json!({ "type": "paragraph", "content": content })
        })
        .collect();
    http.send(
        "POST",
        &format!("{site}/rest/api/3/issue/{key}/comment"),
        &jira_headers(login),
        Some(&json!({ "body": { "type": "doc", "version": 1, "content": paragraphs } })),
    )
    .map(|_| ())
}

/// What the factory block and PR body need besides the item.
pub struct ReviewFacts {
    pub max_tries: u32,
    pub checks_passed: usize,
    pub checks_total: usize,
    pub cost_usd: f64,
    pub harness: String,
}

/// The PR title: `APP-123: Title` or `#12: Title` for sourced items.
pub fn pr_title(item: &Item) -> String {
    match item.source {
        SourceKind::App => item.title.clone(),
        SourceKind::Github | SourceKind::Gitlab => match item.source_ref.rsplit_once('#') {
            Some((_, n)) => format!("#{n}: {}", item.title),
            None => item.title.clone(),
        },
        SourceKind::Jira => format!("{}: {}", item.source_ref, item.title),
    }
}

/// The PR or MR body: what the item asked, how to close its issue, and
/// the machine-readable factory block (section 7.1). `slug` is the repo's
/// path on its host.
pub fn pr_body(item: &Item, slug: &str, facts: &ReviewFacts) -> String {
    let mut out = String::new();
    if !item.body.trim().is_empty() {
        out.push_str(item.body.trim());
        out.push_str("\n\n");
    }
    if !item.acceptance.is_empty() {
        out.push_str("**Done when**\n\n");
        for a in &item.acceptance {
            out.push_str(&format!("- [x] {a}\n"));
        }
        out.push('\n');
    }
    match item.source {
        SourceKind::Github | SourceKind::Gitlab => {
            if let Some((issue_slug, n)) = item.source_ref.rsplit_once('#') {
                if issue_slug.eq_ignore_ascii_case(slug) {
                    out.push_str(&format!("Closes #{n}\n\n"));
                } else {
                    out.push_str(&format!("Closes {}\n\n", item.source_ref));
                }
            }
        }
        SourceKind::Jira => {
            if let Some(link) = &item.link {
                out.push_str(&format!("Jira: [{}]({link})\n\n", item.source_ref));
            }
        }
        _ => {}
    }
    let source = match item.source {
        SourceKind::App => format!(
            "#{} (app)",
            &item.id.as_str()[item.id.as_str().len().saturating_sub(4)..]
        ),
        s => format!("{} ({})", item.source_ref, s.as_str()),
    };
    out.push_str("<!-- agentscope:factory v1 -->\n");
    out.push_str("| | |\n| --- | --- |\n");
    out.push_str(&format!("| Item | {source} |\n"));
    out.push_str(&format!("| Kind | {} |\n", item.kind.as_str()));
    out.push_str(&format!(
        "| Tries | {} of {} |\n",
        item.tries.max(1),
        facts.max_tries
    ));
    out.push_str(&format!(
        "| Verify | {} of {} checks passed |\n",
        facts.checks_passed, facts.checks_total
    ));
    out.push_str(&format!("| Agent | {} |\n", facts.harness));
    if facts.cost_usd > 0.0 {
        out.push_str(&format!("| Cost | ${:.2} |\n", facts.cost_usd));
    }
    out.push_str(&format!("| Loop | agentscope://item/{} |\n", item.id));
    out.push_str("<!-- /agentscope:factory -->\n\n");
    out.push_str("_Built by an AgentScope factory loop. Approve, request changes or reject in AgentScope._\n");
    out
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{ItemId, ItemKind};
    use crate::lifecycle::ItemState;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(String, String, Option<Value>)>>,
        answers: Mutex<Vec<Value>>,
    }

    impl Http for Fake {
        fn send(
            &self,
            m: &str,
            url: &str,
            _h: &[(&str, String)],
            b: Option<&Value>,
        ) -> Result<Value, String> {
            self.calls
                .lock()
                .unwrap()
                .push((m.into(), url.into(), b.cloned()));
            let mut a = self.answers.lock().unwrap();
            Ok(if a.is_empty() {
                Value::Null
            } else {
                a.remove(0)
            })
        }
    }

    fn item(source: SourceKind, source_ref: &str) -> Item {
        Item {
            id: ItemId("019b2a1f00aa11bb22cc".into()),
            repo: "/r".into(),
            source,
            source_ref: source_ref.into(),
            title: "Export CSV".into(),
            kind: ItemKind::Feature,
            priority: 0,
            body: "Add an export.".into(),
            acceptance: vec!["A button".into()],
            labels: vec![],
            link: Some("https://acme.atlassian.net/browse/APP-9".into()),
            state: ItemState::InReview,
            tries: 2,
            claimed_by: None,
            review_url: None,
            review_note: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn facts() -> ReviewFacts {
        ReviewFacts {
            max_tries: 3,
            checks_passed: 4,
            checks_total: 4,
            cost_usd: 1.5,
            harness: "claude-code".into(),
        }
    }

    #[test]
    fn titles_and_bodies_carry_the_source() {
        let gh = item(SourceKind::Github, "acme/billing#7");
        assert_eq!(pr_title(&gh), "#7: Export CSV");
        let body = pr_body(&gh, "acme/billing", &facts());
        assert!(body.contains("Closes #7"));
        assert!(body.contains("- [x] A button"));
        assert!(body.contains("<!-- agentscope:factory v1 -->"));
        assert!(body.contains("| Tries | 2 of 3 |"));
        assert!(body.contains("| Verify | 4 of 4 checks passed |"));
        assert!(pr_body(&gh, "other/repo", &facts()).contains("Closes acme/billing#7"));
        let jira = item(SourceKind::Jira, "APP-9");
        assert_eq!(pr_title(&jira), "APP-9: Export CSV");
        assert!(pr_body(&jira, "acme/billing", &facts()).contains("Jira: [APP-9]("));
        assert_eq!(pr_title(&item(SourceKind::App, "")), "Export CSV");
    }

    #[test]
    fn opens_a_new_pr_or_updates_the_open_one() {
        let f = Fake::default();
        f.answers.lock().unwrap().extend([
            json!([]),
            json!({"number": 12, "html_url": "https://github.com/acme/billing/pull/12"}),
        ]);
        let labels = vec!["factory".to_string()];
        let req = PrRequest {
            head: "factory/x",
            base: "main",
            title: "T".into(),
            body: "B".into(),
            draft: false,
            labels: &labels,
        };
        let pr = github_open_pr(&f, "t", "acme/billing", &req).unwrap();
        assert_eq!(
            pr,
            OpenedPr {
                number: 12,
                url: "https://github.com/acme/billing/pull/12".into()
            }
        );
        let calls = f.calls.lock().unwrap().clone();
        assert!(calls[0]
            .1
            .ends_with("pulls?state=open&head=acme%3Afactory%2Fx"));
        assert_eq!(calls[1].0, "POST");
        assert_eq!(calls[1].2.as_ref().unwrap()["base"], "main");
        assert!(calls[2].1.ends_with("/issues/12/labels"));

        let f = Fake::default();
        f.answers.lock().unwrap().extend([
            json!([{"number": 5}]),
            json!({"number": 5, "html_url": "u"}),
        ]);
        let pr = github_open_pr(&f, "t", "acme/billing", &req).unwrap();
        assert_eq!(pr.number, 5);
        assert_eq!(f.calls.lock().unwrap()[1].0, "PATCH");
    }

    #[test]
    fn jira_transitions_by_target_status() {
        let src: JiraSource = serde_yaml_ng::from_str("site: https://acme.atlassian.net").unwrap();
        let login = JiraLogin {
            email: "e".into(),
            token: "t".into(),
        };
        let f = Fake::default();
        f.answers.lock().unwrap().push(json!({"transitions": [
            {"id": "11", "name": "Start", "to": {"name": "In Progress"}},
            {"id": "31", "name": "Review it", "to": {"name": "In Review"}}]}));
        assert!(jira_transition(&f, &login, &src, "APP-9", "in review").unwrap());
        let calls = f.calls.lock().unwrap().clone();
        assert_eq!(calls[1].2.as_ref().unwrap()["transition"]["id"], "31");

        let f = Fake::default();
        f.answers.lock().unwrap().push(json!({"transitions": []}));
        assert!(!jira_transition(&f, &login, &src, "APP-9", "Done").unwrap());
        assert_eq!(f.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn jira_comments_link_urls() {
        let src: JiraSource = serde_yaml_ng::from_str("site: https://acme.atlassian.net").unwrap();
        let login = JiraLogin {
            email: "e".into(),
            token: "t".into(),
        };
        let f = Fake::default();
        jira_comment(
            &f,
            &login,
            &src,
            "APP-9",
            "PR opened: https://github.com/a/b/pull/1",
        )
        .unwrap();
        let body = f.calls.lock().unwrap()[0].2.clone().unwrap();
        let content = &body["body"]["content"][0]["content"];
        assert_eq!(
            content.as_array().unwrap().last().unwrap()["marks"][0]["attrs"]["href"],
            "https://github.com/a/b/pull/1"
        );
    }

    #[test]
    fn pr_numbers_from_urls() {
        assert_eq!(pr_number("https://github.com/a/b/pull/42"), Some(42));
        assert_eq!(pr_number("https://github.com/a/b/pull/42/"), Some(42));
        assert_eq!(pr_number("nope"), None);
    }
}
