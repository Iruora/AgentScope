//! Syncing GitHub and Jira sources into the queue, with fake HTTP.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use agentscope_factory::sources::{Http, JiraLogin, SourceLogins};
use agentscope_factory::{Factory, FactoryStore, ItemState, SourceKind};
use serde_json::{json, Value};

/// Answers by URL prefix, so each source can be steered on its own.
struct FakeHttp {
    routes: Mutex<Vec<(String, Result<Value, String>)>>,
}

impl FakeHttp {
    fn new() -> Self {
        FakeHttp {
            routes: Mutex::new(Vec::new()),
        }
    }
    fn set(&self, prefix: &str, answer: Result<Value, String>) {
        let mut r = self.routes.lock().unwrap();
        r.retain(|(p, _)| p != prefix);
        r.push((prefix.into(), answer));
    }
}

impl Http for FakeHttp {
    fn send(
        &self,
        _m: &str,
        url: &str,
        _h: &[(&str, String)],
        _b: Option<&Value>,
    ) -> Result<Value, String> {
        let r = self.routes.lock().unwrap();
        r.iter()
            .find(|(p, _)| url.starts_with(p.as_str()))
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| Err(format!("unexpected {url}")))
    }
}

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        assert!(Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["remote", "add", "origin", "git@github.com:acme/billing.git"]);
    std::fs::create_dir_all(d.path().join(".agentscope")).unwrap();
    std::fs::write(
        d.path().join(".agentscope/factory.yml"),
        "version: 1\nqueue:\n  sources:\n    - type: app\n    - type: github\n    - type: jira\n      site: https://acme.atlassian.net\n",
    )
    .unwrap();
    d
}

fn issue(n: u64, title: &str) -> Value {
    json!({"number": n, "title": title, "html_url": format!("https://github.com/acme/billing/issues/{n}"),
           "body": "", "labels": [{"name": "factory"}]})
}

fn factory() -> std::sync::Arc<Factory> {
    let dir = tempfile::tempdir().unwrap();
    Factory::with_store(FactoryStore::open_in_memory().unwrap(), dir.keep())
}

#[test]
fn sync_adds_refreshes_and_closes() {
    let d = repo();
    let f = factory();
    let http = FakeHttp::new();
    let gh = "https://api.github.com/repos/acme/billing/issues";
    let jira = "https://acme.atlassian.net/rest/api/3/search/jql";
    http.set(gh, Ok(json!([issue(1, "One"), issue(2, "Two")])));
    http.set(jira, Ok(json!({"issues": [{"key": "BILL-1", "fields": {"summary": "Jira one", "issuetype": {"name": "Story"}}}], "isLast": true})));
    let mut logins = SourceLogins::default();
    logins.jira.insert(
        "https://acme.atlassian.net".into(),
        JiraLogin {
            email: "e".into(),
            token: "t".into(),
        },
    );

    let r = f.sync(d.path(), &logins, &http).unwrap();
    assert_eq!(r.sources.len(), 2, "{r:?}");
    assert_eq!(
        (r.sources[0].source, r.sources[0].added),
        (SourceKind::Github, 2)
    );
    assert_eq!(
        (r.sources[1].source, r.sources[1].added),
        (SourceKind::Jira, 1)
    );
    let queued = f.list(Some(d.path()), &[ItemState::Queued]).unwrap();
    assert_eq!(queued.len(), 3);
    assert!(queued.iter().any(|i| i.source_ref == "acme/billing#1"));

    // Same answers again: nothing changes.
    let r = f.sync(d.path(), &logins, &http).unwrap();
    assert!(
        r.sources
            .iter()
            .all(|s| s.added + s.updated + s.closed == 0),
        "{r:?}"
    );

    // Issue 1 is renamed, issue 2 is closed; Jira is down and keeps its item.
    http.set(gh, Ok(json!([issue(1, "One, renamed")])));
    http.set(jira, Err("acme.atlassian.net answered 503".into()));
    let r = f.sync(d.path(), &logins, &http).unwrap();
    assert_eq!((r.sources[0].updated, r.sources[0].closed), (1, 1), "{r:?}");
    assert!(r.sources[1].error.as_deref().unwrap().contains("503"));
    let queued = f.list(Some(d.path()), &[ItemState::Queued]).unwrap();
    let titles: Vec<_> = queued.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(queued.len(), 2, "{titles:?}");
    assert!(titles.contains(&"One, renamed") && titles.contains(&"Jira one"));
    let closed = f.list(Some(d.path()), &[ItemState::Closed]).unwrap();
    assert_eq!(closed[0].source_ref, "acme/billing#2");
    assert_eq!(
        f.last_sync(d.path()).unwrap().sources[1].error,
        r.sources[1].error
    );
}

#[test]
fn jira_without_login_reports_and_github_still_syncs() {
    let d = repo();
    let f = factory();
    let http = FakeHttp::new();
    http.set("https://api.github.com/", Ok(json!([issue(5, "Five")])));
    let r = f.sync(d.path(), &SourceLogins::default(), &http).unwrap();
    assert_eq!(r.sources[0].added, 1);
    assert!(r.sources[1].error.as_deref().unwrap().contains("Settings"));
}

#[test]
fn non_github_origin_is_reported() {
    let d = repo();
    Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args([
            "remote",
            "set-url",
            "origin",
            "https://gitlab.com/acme/billing.git",
        ])
        .status()
        .unwrap();
    let f = factory();
    let r = f
        .sync(
            Path::new(d.path()),
            &SourceLogins::default(),
            &FakeHttp::new(),
        )
        .unwrap();
    assert!(r.sources[0]
        .error
        .as_deref()
        .unwrap()
        .contains("github.com"));
}
