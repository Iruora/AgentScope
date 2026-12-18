//! The `agentscope` binary end to end, without the app (local store).
#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

fn git(dir: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap()
        .success());
}

struct Env {
    repo: tempfile::TempDir,
    data: tempfile::TempDir,
    bin: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join("README.md"), "hi\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(
            repo.path(),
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
        let bin = tempfile::tempdir().unwrap();
        let fake = bin.path().join("claude");
        std::fs::write(
            &fake,
            "#!/bin/sh\ncat >/dev/null\necho hello > greeting.txt\necho '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"total_cost_usd\":0.05}'\n",
        )
        .unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
        Env {
            repo,
            data: tempfile::tempdir().unwrap(),
            bin,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agentscope"));
        c.args(args)
            .current_dir(self.repo.path())
            .env("AGENTSCOPE_DATA_DIR", self.data.path())
            .env("AGENTSCOPE_CLAUDE_BIN", self.bin.path().join("claude"));
        c
    }

    fn run(&self, args: &[&str]) -> (bool, String, String) {
        let out = self.cmd(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn json(&self, args: &[&str]) -> Value {
        let (ok, out, err) = self.run(args);
        assert!(ok, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}"))
    }
}

#[test]
fn init_add_run_and_decide_without_the_app() {
    let e = Env::new();
    let (ok, _, err) = e.run(&["factory", "add", "x"]);
    assert!(!ok && err.contains("agentscope factory init"), "{err}");

    let (ok, out, _) = e.run(&["factory", "init"]);
    assert!(ok, "{out}");
    let (ok, _, err) = e.run(&["factory", "init"]);
    assert!(!ok && err.contains("already exists"));
    // The starter verifies with real test commands; point it at the greeting.
    let cfg = e.repo.path().join(".agentscope/factory.yml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("verify:"));
    std::fs::write(
        &cfg,
        "version: 1\nverify:\n  commands:\n    - name: greeting\n      run: grep -q hello greeting.txt\n",
    )
    .unwrap();
    git(e.repo.path(), &["add", "."]);
    git(
        e.repo.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "factory",
        ],
    );

    let item = e.json(&[
        "factory",
        "--json",
        "add",
        "Add a greeting",
        "--kind",
        "feature",
        "--accept",
        "says hello",
    ]);
    let id = item["id"].as_str().unwrap().to_string();
    assert_eq!(item["kind"], "feature");
    let list = e.json(&["factory", "list", "--json", "--state", "queued"]);
    assert_eq!(list[0]["id"], id.as_str());

    let (ok, out, err) = e.run(&["factory", "run", "--headless"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("[acting]") && out.contains("Try 1 passed"),
        "{out}"
    );
    assert!(out.contains("is in_review"), "{out}");

    let (ok, out, _) = e.run(&["factory", "show", &id]);
    assert!(ok && out.contains("verifying -> in_review"), "{out}");

    // The test repo has no GitHub origin, so no PR was opened and approve
    // cannot merge: the item needs the person, with the reason.
    let done = e.json(&["factory", "decide", &id, "approve", "--json"]);
    assert_eq!(done["state"], "needs_you");
    assert!(done["review_note"]
        .as_str()
        .unwrap()
        .contains("merge the branch yourself"));

    let status = e.json(&["factory", "status", "--json"]);
    assert_eq!(status["counts"]["needs_you"], 1);
    let (ok, _, err) = e.run(&["factory", "pause"]);
    assert!(!ok && err.contains("app running"));
}

#[test]
fn mcp_serves_tools_over_stdio() {
    let e = Env::new();
    e.run(&["factory", "init"]);
    let mut child = e
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let msgs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"factory_add_item","arguments":{"title":"Follow-up","kind":"bug"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"factory_list_items","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"factory_current_item","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"nope"}"#,
    ];
    let mut stdin = child.stdin.take().unwrap();
    for m in msgs {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 6, "the notification gets no reply");
    assert_eq!(
        replies[0]["result"]["serverInfo"]["name"],
        "agentscope-factory"
    );
    let tools: Vec<&str> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"factory_current_item") && !tools.iter().any(|t| t.contains("decide")));
    assert_eq!(replies[2]["result"]["isError"], false);
    let listed = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(listed.contains("Follow-up"));
    assert_eq!(replies[4]["result"]["isError"], true);
    assert_eq!(replies[5]["error"]["code"], -32601);
}
