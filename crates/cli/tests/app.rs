//! The `agentscope` binary against a running app's API (the ingest server
//! with the factory routes, as the desktop app mounts them).

use std::process::Command;

use agentscope_core::ingest::IngestServer;
use agentscope_factory::{api, Factory};
use serde_json::Value;
use tokio::sync::mpsc;

#[tokio::test(flavor = "multi_thread")]
async fn talks_to_the_app_with_its_token() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".agentscope")).unwrap();
    std::fs::write(repo.path().join(".agentscope/factory.yml"), "version: 1\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let factory = Factory::open(data.path()).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let (dtx, _drx) = mpsc::channel(8);
    let server = IngestServer::start_with(data.path(), tx, dtx, api::router(factory.clone()))
        .await
        .unwrap();

    let run = |args: Vec<&'static str>| {
        let repo = repo.path().to_path_buf();
        let data = data.path().to_path_buf();
        async move {
            tokio::task::spawn_blocking(move || {
                let out = Command::new(env!("CARGO_BIN_EXE_agentscope"))
                    .args(&args)
                    .arg("--repo")
                    .arg(&repo)
                    .env("AGENTSCOPE_DATA_DIR", &data)
                    .output()
                    .unwrap();
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                )
            })
            .await
            .unwrap()
        }
    };

    let (ok, out, err) = run(vec![
        "factory",
        "add",
        "From the CLI",
        "--label",
        "urgent",
        "--json",
    ])
    .await;
    assert!(ok, "{err}");
    let item: Value = serde_json::from_str(&out).unwrap();
    // It went through the app: the app's factory has it.
    let listed = factory.list(None, &[]).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id.as_str(), item["id"].as_str().unwrap());

    let (ok, out, _) = run(vec!["factory", "pause"]).await;
    assert!(ok && out.contains("Paused"), "{out}");
    let (ok, _, err) = run(vec!["factory", "run"]).await;
    assert!(!ok && err.contains("paused"), "{err}");
    let (ok, out, _) = run(vec!["factory", "status"]).await;
    assert!(
        ok && out.starts_with("Paused") && !out.contains("not running"),
        "{out}"
    );

    // A wrong token is refused.
    let info: Value =
        serde_json::from_slice(&std::fs::read(data.path().join("ingest.json")).unwrap()).unwrap();
    std::fs::write(
        data.path().join("ingest.json"),
        serde_json::json!({"v": 1, "port": info["port"], "token": "wrong", "pid": 1}).to_string(),
    )
    .unwrap();
    let (ok, _, err) = run(vec!["factory", "status"]).await;
    assert!(!ok, "{err}");
    server.stop().await;
}
