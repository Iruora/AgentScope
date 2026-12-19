//! Whole loops through the factory service, with a fake harness.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use agentscope_factory::harness::CLAUDE_BIN_ENV;
use agentscope_factory::runner::Progress;
use agentscope_factory::service::{AddRequest, DecisionKind, DecisionRequest};
use agentscope_factory::{Factory, FactoryError, FactoryStore, ItemState};

static LOCK: Mutex<()> = Mutex::new(());

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repo with a factory.yml whose verify checks greeting.txt.
fn repo(max_tries: u32) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.path().join(".agentscope")).unwrap();
    std::fs::write(
        d.path().join(".agentscope/factory.yml"),
        format!(
            "version: 1\nloops:\n  max_tries: {max_tries}\nverify:\n  commands:\n    - name: greeting\n      run: grep -q hello greeting.txt\n"
        ),
    )
    .unwrap();
    git(d.path(), &["add", "."]);
    git(
        d.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    d
}

/// A fake `claude`: writes "bye" on a first try and "hello" once the prompt
/// says an earlier try failed. It also records the item id it was given.
fn fake_claude(dir: &Path) {
    let p = dir.join("fake-claude.sh");
    std::fs::write(
        &p,
        r#"#!/bin/sh
prompt=$(cat)
echo "$AGENTSCOPE_FACTORY_ITEM" > "$(dirname "$0")/item-env"
echo '{"type":"system","subtype":"init","session_id":"fake"}'
if printf '%s' "$prompt" | grep -q "failed"; then echo hello > greeting.txt; else echo bye > greeting.txt; fi
echo '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.1,"usage":{"output_tokens":3}}'
"#,
    )
    .unwrap();
    Command::new("chmod").arg("+x").arg(&p).status().unwrap();
    std::env::set_var(CLAUDE_BIN_ENV, &p);
}

fn add(f: &Factory, repo: &Path) -> agentscope_factory::Item {
    f.add(AddRequest {
        repo: repo.to_string_lossy().into(),
        title: "Add a greeting".into(),
        acceptance: vec!["greeting.txt says hello".into()],
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn a_loop_retries_with_notes_and_reaches_review() {
    let _g = LOCK.lock().unwrap();
    let r = repo(3);
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let item = add(&f, r.path());

    let mut states = Vec::new();
    let mut tries = Vec::new();
    let done = f
        .run_blocking(None, Some(r.path()), |p| match p {
            Progress::Item { item } => states.push(item.state),
            Progress::Try { report, .. } => tries.push(report.passed),
            Progress::Loop { .. } => {}
        })
        .unwrap();

    assert_eq!(done.state, ItemState::InReview);
    assert_eq!(done.tries, 2);
    assert_eq!(tries, [false, true]);
    use ItemState::*;
    assert_eq!(
        states,
        [Claimed, Context, Acting, Verifying, Acting, Verifying, InReview]
    );
    let env_item = std::fs::read_to_string(bin.path().join("item-env")).unwrap();
    assert_eq!(env_item.trim(), item.id.as_str());

    // The change is committed on the item's branch, not on main.
    let detail = f.get(&item.id).unwrap();
    let wt = detail.worktree.expect("worktree kept for review");
    assert_eq!(
        std::fs::read_to_string(Path::new(&wt).join("greeting.txt")).unwrap(),
        "hello\n"
    );
    assert!(git(Path::new(&wt), &["log", "-1", "--format=%s"]).contains("Add a greeting"));
    assert!(!r.path().join("greeting.txt").exists());

    // A person asks for changes: back to the queue with the note.
    let back = f
        .decide(DecisionRequest {
            item: item.id.clone(),
            decision: DecisionKind::Changes,
            note: Some("say hello louder".into()),
            by: None,
            requeue: false,
        })
        .unwrap();
    assert_eq!(back.state, Queued);
    // Changes without a note are refused.
    let err = f.decide(DecisionRequest {
        item: item.id.clone(),
        decision: DecisionKind::Changes,
        note: None,
        by: None,
        requeue: false,
    });
    assert!(matches!(err, Err(FactoryError::BadRequest(_))));

    // The rerun reuses the branch; its prompt carries the reviewer's note,
    // so the fake writes hello on the first try.
    let again = f.run_blocking(Some(&item.id), None, |_| {}).unwrap();
    assert_eq!(again.state, InReview);
    assert_eq!(again.tries, 1);
}

#[test]
fn running_out_of_tries_needs_you_and_limits_hold() {
    let _g = LOCK.lock().unwrap();
    let r = repo(1);
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let item = add(&f, r.path());

    let done = f.run_blocking(Some(&item.id), None, |_| {}).unwrap();
    assert_eq!(done.state, ItemState::NeedsYou);
    let history = f.get(&item.id).unwrap().history;
    assert!(history.iter().any(|e| e.to == ItemState::NeedsYou));

    // Nothing queued now.
    assert!(matches!(
        f.run_blocking(None, Some(r.path()), |_| {}),
        Err(FactoryError::QueueEmpty)
    ));
    // Paused factories start nothing.
    f.requeue(&item.id).unwrap();
    f.set_paused(true);
    assert!(matches!(
        f.run_blocking(None, Some(r.path()), |_| {}),
        Err(FactoryError::Paused)
    ));
    f.set_paused(false);
    let s = f.status().unwrap();
    assert_eq!(s.counts.get(&ItemState::Queued), Some(&1));
}

#[test]
fn adding_needs_a_factory_file_and_a_title() {
    let d = tempfile::tempdir().unwrap();
    let f = Factory::with_store(FactoryStore::open_in_memory().unwrap(), d.path().join("wt"));
    let req = |title: &str| AddRequest {
        repo: d.path().to_string_lossy().into(),
        title: title.into(),
        ..Default::default()
    };
    assert!(matches!(f.add(req("x")), Err(FactoryError::NoConfig(_))));
    assert!(matches!(f.add(req("  ")), Err(FactoryError::BadRequest(_))));
}

#[test]
fn live_state_diff_and_stop() {
    let _g = LOCK.lock().unwrap();
    let r = repo(3);
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let item = add(&f, r.path());
    f.run_blocking(Some(&item.id), None, |_| {}).unwrap();

    let d = f.get(&item.id).unwrap();
    let live = d.live.expect("this process ran the loop");
    assert!(!live.running);
    assert_eq!(live.tries.len(), 2);
    assert!((live.spent_usd - 0.2).abs() < 1e-9);
    let diff = f.diff(&item.id).unwrap();
    assert!(diff.contains("+hello"), "{diff}");
    assert!(matches!(f.stop(&item.id), Err(FactoryError::NotRunning(_))));

    // A slow harness, stopped from another thread.
    let slow = bin.path().join("slow.sh");
    std::fs::write(&slow, "#!/bin/sh\ncat >/dev/null\nsleep 30\n").unwrap();
    Command::new("chmod").arg("+x").arg(&slow).status().unwrap();
    std::env::set_var(CLAUDE_BIN_ENV, &slow);
    let second = f
        .add(AddRequest {
            repo: r.path().to_string_lossy().into(),
            title: "Slow one".into(),
            ..Default::default()
        })
        .unwrap();
    let f2 = f.clone();
    let id2 = second.id.clone();
    let stopper = std::thread::spawn(move || {
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if f2.stop(&id2).is_ok() {
                return true;
            }
        }
        false
    });
    let started = std::time::Instant::now();
    let done = f.run_blocking(Some(&second.id), None, |_| {}).unwrap();
    assert!(stopper.join().unwrap());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(done.state, ItemState::NeedsYou);
    let last = f.get(&second.id).unwrap().history.pop().unwrap();
    assert!(format!("{:?}", last.event).contains("stopped by you"));
}

/// Fake GitHub: answers by method and URL suffix, records every call.
struct FakeGithub {
    calls: Mutex<Vec<(String, String, Option<serde_json::Value>)>>,
}

impl agentscope_factory::sources::Http for FakeGithub {
    fn send(
        &self,
        m: &str,
        url: &str,
        _h: &[(&str, String)],
        b: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((m.into(), url.into(), b.cloned()));
        use serde_json::json;
        Ok(match (m, url) {
            ("GET", u) if u.contains("/pulls?state=open") => json!([]),
            ("POST", u) if u.ends_with("/pulls") => {
                json!({"number": 12, "html_url": "https://github.com/acme/billing/pull/12"})
            }
            ("PUT", u) if u.ends_with("/pulls/12/merge") => json!({"merged": true}),
            _ => json!({}),
        })
    }
}

#[test]
fn a_passing_loop_opens_a_pr_and_approve_merges_it() {
    let _g = LOCK.lock().unwrap();
    let r = repo(3);
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        r.path(),
        &["remote", "add", "origin", "git@github.com:acme/billing.git"],
    );
    // Pushes go to the local bare repo; the fetch URL still names GitHub.
    git(
        r.path(),
        &[
            "config",
            "remote.origin.pushurl",
            &remote.path().to_string_lossy(),
        ],
    );
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let gh = std::sync::Arc::new(FakeGithub {
        calls: Mutex::new(Vec::new()),
    });
    f.set_http(gh.clone());
    f.set_logins(std::sync::Arc::new(|| {
        agentscope_factory::sources::SourceLogins {
            github_token: Some("t".into()),
            ..Default::default()
        }
    }));
    let item = add(&f, r.path());

    let done = f.run_blocking(Some(&item.id), None, |_| {}).unwrap();
    assert_eq!(done.state, ItemState::InReview);
    assert_eq!(
        done.review_url.as_deref(),
        Some("https://github.com/acme/billing/pull/12")
    );
    assert_eq!(done.review_note, None);
    let branches = git(remote.path(), &["branch", "--list"]);
    assert!(branches.contains("factory/"), "pushed: {branches}");
    {
        let calls = gh.calls.lock().unwrap();
        let open = calls
            .iter()
            .find(|c| c.0 == "POST" && c.1.ends_with("/pulls"))
            .unwrap();
        let body = open.2.as_ref().unwrap();
        assert_eq!(body["base"], "main");
        assert!(body["body"]
            .as_str()
            .unwrap()
            .contains("<!-- agentscope:factory v1 -->"));
    }

    let shipped = f
        .decide(DecisionRequest {
            item: item.id.clone(),
            decision: DecisionKind::Approve,
            note: None,
            by: None,
            requeue: false,
        })
        .unwrap();
    assert_eq!(shipped.state, ItemState::Shipped);
    assert!(gh
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.0 == "PUT" && c.1.ends_with("/pulls/12/merge")));
}

#[test]
fn without_github_the_item_says_why_and_approve_needs_you() {
    let _g = LOCK.lock().unwrap();
    let r = repo(3);
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let item = add(&f, r.path());
    let done = f.run_blocking(Some(&item.id), None, |_| {}).unwrap();
    assert_eq!(done.state, ItemState::InReview);
    assert!(done.review_url.is_none());
    assert!(
        done.review_note
            .as_deref()
            .unwrap()
            .contains("no origin remote"),
        "{:?}",
        done.review_note
    );
    let after = f
        .decide(DecisionRequest {
            item: item.id.clone(),
            decision: DecisionKind::Approve,
            note: None,
            by: None,
            requeue: false,
        })
        .unwrap();
    assert_eq!(after.state, ItemState::NeedsYou);
    assert!(after
        .review_note
        .as_deref()
        .unwrap()
        .contains("merge the branch yourself"));
}

/// One recorded call: method, URL, headers, body.
type Call = (
    String,
    String,
    Vec<(String, String)>,
    Option<serde_json::Value>,
);

/// Fake GitLab: answers merge request calls, records every call.
struct FakeGitlab {
    calls: Mutex<Vec<Call>>,
}

impl agentscope_factory::sources::Http for FakeGitlab {
    fn send(
        &self,
        m: &str,
        url: &str,
        h: &[(&str, String)],
        b: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.calls.lock().unwrap().push((
            m.into(),
            url.into(),
            h.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            b.cloned(),
        ));
        use serde_json::json;
        Ok(match (m, url) {
            ("GET", u) if u.contains("/merge_requests?state=opened") => json!([]),
            ("POST", u) if u.ends_with("/merge_requests") => json!({
                "iid": 7,
                "web_url": "https://gitlab.acme.com/team/billing/-/merge_requests/7"
            }),
            ("PUT", u) if u.ends_with("/merge_requests/7/merge") => json!({"state": "merged"}),
            _ => json!({}),
        })
    }
}

#[test]
fn on_gitlab_a_passing_loop_opens_a_merge_request_and_approve_merges_it() {
    let _g = LOCK.lock().unwrap();
    let r = repo(3);
    let yml = r.path().join(".agentscope/factory.yml");
    let mut cfg = std::fs::read_to_string(&yml).unwrap();
    cfg.push_str("code_host:\n  type: gitlab\n  draft: true\n  labels: [factory, bot]\n");
    std::fs::write(&yml, cfg).unwrap();
    git(
        r.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qam",
            "gitlab",
        ],
    );
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        r.path(),
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.acme.com:team/billing.git",
        ],
    );
    git(
        r.path(),
        &[
            "config",
            "remote.origin.pushurl",
            &remote.path().to_string_lossy(),
        ],
    );
    let bin = tempfile::tempdir().unwrap();
    fake_claude(bin.path());
    let data = tempfile::tempdir().unwrap();
    let f = Factory::open(data.path()).unwrap();
    let gl = std::sync::Arc::new(FakeGitlab {
        calls: Mutex::new(Vec::new()),
    });
    f.set_http(gl.clone());
    f.set_logins(std::sync::Arc::new(|| {
        let mut l = agentscope_factory::sources::SourceLogins::default();
        l.gitlab
            .insert("gitlab.acme.com".into(), "glpat-test".into());
        l
    }));
    let item = add(&f, r.path());

    let done = f.run_blocking(Some(&item.id), None, |_| {}).unwrap();
    assert_eq!(done.state, ItemState::InReview);
    assert_eq!(
        done.review_url.as_deref(),
        Some("https://gitlab.acme.com/team/billing/-/merge_requests/7")
    );
    {
        let calls = gl.calls.lock().unwrap();
        let open = calls
            .iter()
            .find(|c| c.0 == "POST" && c.1.ends_with("/merge_requests"))
            .unwrap();
        assert_eq!(
            open.1,
            "https://gitlab.acme.com/api/v4/projects/team%2Fbilling/merge_requests"
        );
        assert!(open
            .2
            .iter()
            .any(|(k, v)| k == "PRIVATE-TOKEN" && v == "glpat-test"));
        let body = open.3.as_ref().unwrap();
        assert_eq!(body["target_branch"], "main");
        assert_eq!(body["labels"], "factory,bot");
        assert!(body["title"].as_str().unwrap().starts_with("Draft: "));
        assert!(body["description"]
            .as_str()
            .unwrap()
            .contains("<!-- agentscope:factory v1 -->"));
    }

    let shipped = f
        .decide(DecisionRequest {
            item: item.id.clone(),
            decision: DecisionKind::Approve,
            note: None,
            by: None,
            requeue: false,
        })
        .unwrap();
    assert_eq!(shipped.state, ItemState::Shipped);
    let calls = gl.calls.lock().unwrap();
    let merge = calls
        .iter()
        .find(|c| c.0 == "PUT" && c.1.ends_with("/merge_requests/7/merge"))
        .unwrap();
    assert_eq!(merge.3.as_ref().unwrap()["squash"], true);
}
