//! Queue sources other than the app: GitHub issues and Jira Cloud
//! (docs/FACTORY.md section 4). A sync reads the open, labelled issues of a
//! source and turns each into a [`NewItem`]; the service adds new ones,
//! refreshes queued ones and closes queued ones that left the source.
//!
//! Credentials come from the caller ([`SourceLogins`]) and never enter
//! items, prompts or logs.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::JiraSource;
use crate::item::{ItemKind, NewItem, SourceKind};

/// Pages read per source and sync, so a huge filter cannot stall a poll.
const MAX_PAGES: usize = 10;

/// What the caller can sign in with. Missing logins make that source fail
/// with a message that says how to connect it.
#[derive(Debug, Clone, Default)]
pub struct SourceLogins {
    /// A GitHub token. Without one, public repos still work (rate limited).
    pub github_token: Option<String>,
    /// Jira Cloud logins by site URL (`https://acme.atlassian.net`).
    pub jira: BTreeMap<String, JiraLogin>,
    /// GitLab personal access tokens by server (`gitlab.com`). `*` serves
    /// any server.
    pub gitlab: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct JiraLogin {
    pub email: String,
    pub token: String,
}

impl SourceLogins {
    /// The Jira login for `site`, ignoring a trailing slash and case. A
    /// login stored under `*` serves any site.
    pub fn jira_for(&self, site: &str) -> Option<&JiraLogin> {
        let want = normalize_site(site);
        self.jira
            .iter()
            .find(|(s, _)| normalize_site(s) == want)
            .or_else(|| self.jira.iter().find(|(s, _)| s.as_str() == "*"))
            .map(|(_, l)| l)
    }

    /// The token for a code host: GitHub's, or the GitLab server's.
    pub fn token_for(&self, host: &crate::host::Host) -> Option<String> {
        match host {
            crate::host::Host::Github { .. } => self.github_token.clone(),
            crate::host::Host::Gitlab { .. } => {
                let d = host.domain();
                self.gitlab
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&d))
                    .or_else(|| self.gitlab.iter().find(|(k, _)| k.as_str() == "*"))
                    .map(|(_, t)| t.clone())
            }
        }
    }

    /// Logins from the environment, for the CLI and CI: `GITHUB_TOKEN` or
    /// `GH_TOKEN`, else the `gh` CLI's login; `JIRA_EMAIL` with
    /// `JIRA_API_TOKEN` for any Jira site.
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let mut logins = SourceLogins {
            github_token: var("GITHUB_TOKEN")
                .or_else(|| var("GH_TOKEN"))
                .or_else(gh_token),
            jira: BTreeMap::new(),
            gitlab: BTreeMap::new(),
        };
        if let Some(t) = var("GITLAB_TOKEN") {
            logins.gitlab.insert("*".into(), t);
        }
        if let (Some(email), Some(token)) = (var("JIRA_EMAIL"), var("JIRA_API_TOKEN")) {
            logins.jira.insert("*".into(), JiraLogin { email, token });
        }
        logins
    }
}

pub fn normalize_site(site: &str) -> String {
    site.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// The JSON-over-HTTPS calls the factory makes, so tests can fake them.
pub trait Http: Send + Sync {
    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, String>;

    fn get(&self, url: &str, headers: &[(&str, String)]) -> Result<Value, String> {
        self.send("GET", url, headers, None)
    }
}

/// [`Http`] over ureq, with a 30 second limit per call.
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl Default for UreqHttp {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent("agentscope-factory")
            .build()
            .into();
        UreqHttp { agent }
    }
}

impl Http for UreqHttp {
    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let host = url.split('/').nth(2).unwrap_or(url).to_string();
        let sent = match method {
            "GET" => {
                let mut req = self.agent.get(url);
                for (k, v) in headers {
                    req = req.header(*k, v);
                }
                req.call()
            }
            _ => {
                let mut req = match method {
                    "POST" => self.agent.post(url),
                    "PUT" => self.agent.put(url),
                    "PATCH" => self.agent.patch(url),
                    other => return Err(format!("unsupported method {other}")),
                };
                for (k, v) in headers {
                    req = req.header(*k, v);
                }
                req.send_json(body.cloned().unwrap_or(Value::Null))
            }
        };
        let mut resp = sent.map_err(|e| format!("cannot reach {host}: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(body);
        }
        let detail = body
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                body.get("errorMessages")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let hint = match status {
            401 => " (check the login in Settings)",
            403 => " (no access, or rate limited)",
            404 => " (not found, or no access)",
            _ => "",
        };
        Err(format!(
            "{host} answered {status}{hint}{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ))
    }
}

/// What one source did in a sync.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceSync {
    pub source: SourceKind,
    /// Where it read from, for people: `Iruora/app issues labelled factory`.
    pub name: String,
    pub added: u32,
    pub updated: u32,
    /// Queued items whose issue was closed or lost its label.
    pub closed: u32,
    pub error: Option<String>,
}

/// The last sync of one repo.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncReport {
    pub repo: String,
    pub at: chrono::DateTime<chrono::Utc>,
    pub sources: Vec<SourceSync>,
}

/// A token from the GitHub CLI's login, if `gh` is installed and signed in.
pub fn gh_token() -> Option<String> {
    let candidates = [
        "gh",
        "/opt/homebrew/bin/gh",
        "/usr/local/bin/gh",
        "/usr/bin/gh",
    ];
    for gh in candidates {
        let Ok(out) = Command::new(gh).args(["auth", "token"]).output() else {
            continue;
        };
        if out.status.success() {
            let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    None
}

/// `owner/name` of the repo's `origin` on github.com.
pub fn github_slug(repo: &Path) -> Option<String> {
    slug_from_remote(&crate::host::origin_url(repo)?)
}

fn slug_from_remote(url: &str) -> Option<String> {
    match crate::host::from_remote(url, &crate::config::CodeHost::default()) {
        Ok(crate::host::Host::Github { slug }) => Some(slug),
        _ => None,
    }
}

/// Open issues of a GitLab project that carry `label`.
pub fn fetch_gitlab(
    http: &dyn Http,
    base: &str,
    project: &str,
    label: &str,
    token: Option<&str>,
) -> Result<Vec<NewItem>, String> {
    let mut headers = vec![("Accept", "application/json".to_string())];
    if let Some(t) = token {
        headers.push(("PRIVATE-TOKEN", t.to_string()));
    }
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let url = format!(
            "{}/api/v4/projects/{}/issues?state=opened&labels={}&per_page=100&page={page}",
            base.trim_end_matches('/'),
            encode(project),
            encode(label)
        );
        let list = http.get(&url, &headers)?;
        let issues = list
            .as_array()
            .ok_or("GitLab sent something other than a list")?;
        for issue in issues {
            let labels: Vec<String> = issue["labels"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|l| l.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let body = issue["description"]
                .as_str()
                .unwrap_or("")
                .replace("\r\n", "\n");
            out.push(NewItem {
                source: SourceKind::Gitlab,
                source_ref: format!("{project}#{}", issue["iid"].as_u64().unwrap_or(0)),
                title: issue["title"].as_str().unwrap_or("").trim().to_string(),
                kind: kind_from_labels(&labels),
                acceptance: acceptance_from_text(&body),
                body,
                labels,
                link: issue["web_url"].as_str().map(str::to_string),
            });
        }
        if issues.len() < 100 {
            break;
        }
    }
    Ok(out)
}

/// Open issues of `slug` that carry `label`. Pull requests are skipped.
pub fn fetch_github(
    http: &dyn Http,
    slug: &str,
    label: &str,
    token: Option<&str>,
) -> Result<Vec<NewItem>, String> {
    let mut headers = vec![
        ("Accept", "application/vnd.github+json".to_string()),
        ("X-GitHub-Api-Version", "2022-11-28".to_string()),
    ];
    if let Some(t) = token {
        headers.push(("Authorization", format!("Bearer {t}")));
    }
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let url = format!(
            "https://api.github.com/repos/{slug}/issues?state=open&labels={}&per_page=100&page={page}",
            encode(label)
        );
        let list = http.get(&url, &headers)?;
        let issues = list
            .as_array()
            .ok_or("GitHub sent something other than a list")?;
        for issue in issues {
            if issue.get("pull_request").is_some() {
                continue;
            }
            out.push(github_item(slug, issue));
        }
        if issues.len() < 100 {
            break;
        }
    }
    Ok(out)
}

fn github_item(slug: &str, issue: &Value) -> NewItem {
    let labels: Vec<String> = issue["labels"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| l["name"].as_str().or(l.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let body = issue["body"].as_str().unwrap_or("").replace("\r\n", "\n");
    NewItem {
        source: SourceKind::Github,
        source_ref: format!("{slug}#{}", issue["number"].as_u64().unwrap_or(0)),
        title: issue["title"].as_str().unwrap_or("").trim().to_string(),
        kind: kind_from_labels(&labels),
        acceptance: acceptance_from_text(&body),
        body,
        labels,
        link: issue["html_url"].as_str().map(str::to_string),
    }
}

fn kind_from_labels(labels: &[String]) -> ItemKind {
    for l in labels {
        match l.to_ascii_lowercase().as_str() {
            "bug" | "type: bug" | "kind/bug" => return ItemKind::Bug,
            "enhancement" | "feature" | "type: feature" | "kind/feature" => {
                return ItemKind::Feature
            }
            "question" | "ask" => return ItemKind::Ask,
            "task" | "chore" => return ItemKind::Task,
            _ => {}
        }
    }
    ItemKind::Task
}

/// Issues that match the source's JQL on a Jira Cloud site.
pub fn fetch_jira(
    http: &dyn Http,
    src: &JiraSource,
    login: Option<&JiraLogin>,
) -> Result<Vec<NewItem>, String> {
    let login = login.ok_or_else(|| {
        format!(
            "no Jira login for {}: connect it in Settings, Work sources",
            src.site
        )
    })?;
    let site = src.site.trim_end_matches('/');
    let headers = [
        ("Accept", "application/json".to_string()),
        ("Authorization", basic_auth(&login.email, &login.token)),
    ];
    let mut fields = "summary,issuetype,description,labels,priority".to_string();
    if let Some(f) = &src.acceptance_field {
        fields.push(',');
        fields.push_str(f);
    }
    let mut out = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut url = format!(
            "{site}/rest/api/3/search/jql?jql={}&fields={}&maxResults=50",
            encode(&src.jql),
            encode(&fields)
        );
        if let Some(t) = &next {
            url.push_str(&format!("&nextPageToken={}", encode(t)));
        }
        let page = http.get(&url, &headers)?;
        let issues = page["issues"].as_array().ok_or("Jira sent no issue list")?;
        out.extend(issues.iter().map(|i| jira_item(site, src, i)));
        next = page["nextPageToken"].as_str().map(str::to_string);
        if next.is_none() || page["isLast"].as_bool() == Some(true) {
            break;
        }
    }
    Ok(out)
}

fn jira_item(site: &str, src: &JiraSource, issue: &Value) -> NewItem {
    let key = issue["key"].as_str().unwrap_or("").to_string();
    let f = &issue["fields"];
    let body = text_of(&f["description"]);
    let mut labels: Vec<String> = f["labels"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    // The priority name ("High") joins the labels so queue.priority_labels
    // orders Jira items like the others.
    if let Some(p) = f["priority"]["name"].as_str() {
        labels.push(p.to_ascii_lowercase());
    }
    let acceptance = match src.acceptance_field.as_deref().map(|name| &f[name]) {
        Some(v) if !v.is_null() => list_lines(&text_of(v)),
        _ => acceptance_from_text(&body),
    };
    NewItem {
        source: SourceKind::Jira,
        source_ref: key.clone(),
        title: f["summary"].as_str().unwrap_or("").trim().to_string(),
        kind: ItemKind::from_jira_type(f["issuetype"]["name"].as_str().unwrap_or("")),
        body,
        acceptance,
        labels,
        link: Some(format!("{site}/browse/{key}")),
    }
}

/// Plain text of a Jira field: a string, or an Atlassian Document Format
/// tree rendered as light Markdown (headings, bullets, paragraphs).
pub fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.replace("\r\n", "\n"),
        Value::Object(_) => {
            let mut out = String::new();
            adf(v, &mut out, 0);
            out.trim().to_string()
        }
        _ => String::new(),
    }
}

fn adf(node: &Value, out: &mut String, depth: usize) {
    let kids = node["content"].as_array();
    let walk = |out: &mut String, depth: usize| {
        for k in kids.into_iter().flatten() {
            adf(k, out, depth);
        }
    };
    match node["type"].as_str().unwrap_or("") {
        "text" => out.push_str(node["text"].as_str().unwrap_or("")),
        "hardBreak" => out.push('\n'),
        "mention" | "emoji" => out.push_str(node["attrs"]["text"].as_str().unwrap_or("")),
        "inlineCard" => out.push_str(node["attrs"]["url"].as_str().unwrap_or("")),
        "heading" => {
            let level = node["attrs"]["level"].as_u64().unwrap_or(2).clamp(1, 6) as usize;
            out.push_str(&"#".repeat(level));
            out.push(' ');
            walk(out, depth);
            out.push_str("\n\n");
        }
        "paragraph" => {
            walk(out, depth);
            out.push_str(if depth > 0 { "\n" } else { "\n\n" });
        }
        "bulletList" | "orderedList" | "taskList" => {
            walk(out, depth + 1);
            if depth == 0 {
                out.push('\n');
            }
        }
        "listItem" | "taskItem" => {
            out.push_str(&"  ".repeat(depth.saturating_sub(1)));
            out.push_str("- ");
            let mut item = String::new();
            for k in kids.into_iter().flatten() {
                adf(k, &mut item, depth);
            }
            out.push_str(item.trim_end());
            out.push('\n');
        }
        "codeBlock" => {
            out.push_str("```\n");
            walk(out, depth);
            out.push_str("\n```\n\n");
        }
        "rule" => out.push_str("---\n\n"),
        _ => walk(out, depth),
    }
}

/// The list under an "Acceptance criteria" or "Done when" heading, if any.
pub fn acceptance_from_text(body: &str) -> Vec<String> {
    let mut lines = body.lines();
    let is_heading = |l: &str| {
        let t = l
            .trim()
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim_matches('_')
            .trim_end_matches(':')
            .trim()
            .to_ascii_lowercase();
        matches!(
            t.as_str(),
            "acceptance criteria" | "acceptance" | "done when" | "definition of done"
        )
    };
    if !lines.any(is_heading) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for l in lines {
        let t = l.trim();
        if t.starts_with('#') || (t.starts_with("**") && t.ends_with("**") && t.len() > 4) {
            break;
        }
        if let Some(item) = list_item(t) {
            out.push(item);
        } else if !t.is_empty() && !out.is_empty() {
            break;
        }
    }
    out
}

/// Each non-empty line, without its bullet.
fn list_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| list_item(l.trim()).unwrap_or_else(|| l.trim().to_string()))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

fn list_item(t: &str) -> Option<String> {
    let rest = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
        .or_else(|| {
            let digits = t.find(|c: char| !c.is_ascii_digit())?;
            (digits > 0)
                .then(|| {
                    t[digits..]
                        .strip_prefix(". ")
                        .or_else(|| t[digits..].strip_prefix(") "))
                })
                .flatten()
        })?;
    let rest = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
        .or_else(|| rest.strip_prefix("[X] "))
        .unwrap_or(rest)
        .trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Percent-encodes a query value or a GitLab project path.
pub(crate) fn encode(s: &str) -> String {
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

/// The `Authorization` value for a Jira Cloud email and API token.
pub fn basic_auth(email: &str, token: &str) -> String {
    format!(
        "Basic {}",
        base64(&format!("{}:{}", email.trim(), token.trim()))
    )
}

fn base64(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    pub struct FakeHttp {
        pub pages: Mutex<Vec<Value>>,
        pub urls: Mutex<Vec<String>>,
    }

    impl Http for FakeHttp {
        fn send(
            &self,
            _m: &str,
            url: &str,
            _h: &[(&str, String)],
            _b: Option<&Value>,
        ) -> Result<Value, String> {
            self.urls.lock().unwrap().push(url.to_string());
            let mut p = self.pages.lock().unwrap();
            if p.is_empty() {
                Err("no more pages".into())
            } else {
                Ok(p.remove(0))
            }
        }
    }

    fn fake(pages: Vec<Value>) -> FakeHttp {
        FakeHttp {
            pages: Mutex::new(pages),
            urls: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn remotes_give_slugs() {
        for url in [
            "git@github.com:Iruora/AgentScope.git",
            "https://github.com/Iruora/AgentScope",
            "https://github.com/Iruora/AgentScope.git/",
            "ssh://git@github.com/Iruora/AgentScope.git",
            "https://x-access-token:abc@github.com/Iruora/AgentScope.git",
        ] {
            assert_eq!(
                slug_from_remote(url).as_deref(),
                Some("Iruora/AgentScope"),
                "{url}"
            );
        }
        assert_eq!(slug_from_remote("https://gitlab.com/a/b.git"), None);
        assert_eq!(slug_from_remote("https://github.com/a"), None);
    }

    #[test]
    fn github_issues_become_items_and_skip_prs() {
        let http = fake(vec![json!([
            {"number": 7, "title": " Export CSV ", "html_url": "https://github.com/o/r/issues/7",
             "body": "Add export.\r\n\r\n## Acceptance criteria\r\n- [ ] A button\r\n- [x] One row per session\r\n\r\n## Notes\r\n- not this",
             "labels": [{"name": "factory"}, {"name": "enhancement"}, {"name": "high"}]},
            {"number": 8, "title": "A PR", "pull_request": {}, "labels": []}
        ])]);
        let items = fetch_github(&http, "o/r", "factory", Some("t")).unwrap();
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!(i.source_ref, "o/r#7");
        assert_eq!(i.title, "Export CSV");
        assert_eq!(i.kind, ItemKind::Feature);
        assert_eq!(i.acceptance, vec!["A button", "One row per session"]);
        assert_eq!(i.link.as_deref(), Some("https://github.com/o/r/issues/7"));
        assert!(http.urls.lock().unwrap()[0].contains("labels=factory&"));
    }

    #[test]
    fn jira_issues_become_items_across_pages() {
        let adf = json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Tax is off by a cent."}]},
            {"type": "heading", "attrs": {"level": 3}, "content": [{"type": "text", "text": "Acceptance criteria"}]},
            {"type": "bulletList", "content": [
                {"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Round per line"}]}]},
                {"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "A test covers EUR"}]}]}
            ]}
        ]});
        let http = fake(vec![
            json!({"issues": [{"key": "BILL-91", "fields": {"summary": "Fix tax", "issuetype": {"name": "Bug"},
                "description": adf, "labels": ["factory"], "priority": {"name": "High"}}}],
                "nextPageToken": "p2"}),
            json!({"issues": [{"key": "BILL-92", "fields": {"summary": "Docs", "issuetype": {"name": "Task"},
                "description": null, "labels": [], "priority": null}}], "isLast": true}),
        ]);
        let src: JiraSource = serde_yaml_ng::from_str("site: https://acme.atlassian.net/").unwrap();
        let login = JiraLogin {
            email: "a@b.c".into(),
            token: "t".into(),
        };
        let items = fetch_jira(&http, &src, Some(&login)).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].source_ref, "BILL-91");
        assert_eq!(items[0].kind, ItemKind::Bug);
        assert_eq!(
            items[0].acceptance,
            vec!["Round per line", "A test covers EUR"]
        );
        assert!(items[0].body.starts_with("Tax is off by a cent."));
        assert_eq!(items[0].labels, vec!["factory", "high"]);
        assert_eq!(
            items[0].link.as_deref(),
            Some("https://acme.atlassian.net/browse/BILL-91")
        );
        assert_eq!(items[1].kind, ItemKind::Task);
        let urls = http.urls.lock().unwrap();
        assert!(urls[0].contains("/rest/api/3/search/jql?jql=labels%20%3D%20factory"));
        assert!(urls[1].ends_with("&nextPageToken=p2"));
    }

    #[test]
    fn jira_needs_a_login() {
        let src: JiraSource = serde_yaml_ng::from_str("site: https://acme.atlassian.net").unwrap();
        let err = fetch_jira(&fake(vec![]), &src, None).unwrap_err();
        assert!(err.contains("connect it in Settings"), "{err}");
    }

    #[test]
    fn acceptance_reads_bold_and_numbered_lists() {
        let body = "Intro\n\n**Done when:**\n1. First\n2) Second\n\nMore text";
        assert_eq!(acceptance_from_text(body), vec!["First", "Second"]);
        assert!(acceptance_from_text("no heading\n- a").is_empty());
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64("a@b.c:t"), "YUBiLmM6dA==");
        assert_eq!(base64("abc"), "YWJj");
        assert_eq!(base64("ab"), "YWI=");
    }

    #[test]
    fn logins_match_sites_loosely() {
        let mut l = SourceLogins::default();
        l.jira.insert(
            "https://Acme.atlassian.net/".into(),
            JiraLogin {
                email: "e".into(),
                token: "t".into(),
            },
        );
        assert!(l.jira_for("https://acme.atlassian.net").is_some());
        assert!(l.jira_for("https://other.atlassian.net").is_none());
    }

    #[test]
    fn gitlab_issues_become_items() {
        struct Fake;
        impl Http for Fake {
            fn send(
                &self,
                _m: &str,
                url: &str,
                h: &[(&str, String)],
                _b: Option<&Value>,
            ) -> Result<Value, String> {
                assert_eq!(
                    url,
                    "https://gitlab.acme.com/api/v4/projects/team%2Fsub%2Fapp/issues?state=opened&labels=factory&per_page=100&page=1"
                );
                assert!(h.iter().any(|(k, v)| *k == "PRIVATE-TOKEN" && v == "tok"));
                Ok(serde_json::json!([{
                    "iid": 4,
                    "title": " Fix the export ",
                    "description": "Broken.\r\n\n## Acceptance\n- CSV opens\n",
                    "labels": ["factory", "bug"],
                    "web_url": "https://gitlab.acme.com/team/sub/app/-/issues/4"
                }]))
            }
        }
        let items = fetch_gitlab(
            &Fake,
            "https://gitlab.acme.com/",
            "team/sub/app",
            "factory",
            Some("tok"),
        )
        .unwrap();
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!(i.source, SourceKind::Gitlab);
        assert_eq!(i.source_ref, "team/sub/app#4");
        assert_eq!(i.title, "Fix the export");
        assert_eq!(i.kind, crate::item::ItemKind::Bug);
        assert_eq!(
            i.link.as_deref(),
            Some("https://gitlab.acme.com/team/sub/app/-/issues/4")
        );
    }

    #[test]
    fn gitlab_tokens_by_server_then_any() {
        let mut l = SourceLogins::default();
        let host = crate::host::Host::Gitlab {
            base: "https://gitlab.acme.com".into(),
            project: "a/b".into(),
        };
        assert_eq!(l.token_for(&host), None);
        l.gitlab.insert("*".into(), "any".into());
        assert_eq!(l.token_for(&host).as_deref(), Some("any"));
        l.gitlab.insert("GitLab.acme.com".into(), "mine".into());
        assert_eq!(l.token_for(&host).as_deref(), Some("mine"));
    }
}
