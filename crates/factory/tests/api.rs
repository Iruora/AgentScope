//! The local API's routes, called in-process.

use agentscope_factory::api::router;
use agentscope_factory::{Factory, FactoryStore};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn items_flow_through_the_api() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".agentscope")).unwrap();
    std::fs::write(repo.path().join(".agentscope/factory.yml"), "version: 1\n").unwrap();
    let f = Factory::with_store(
        FactoryStore::open_in_memory().unwrap(),
        repo.path().join("wt"),
    );
    let app = router(f);
    let r = repo.path().to_string_lossy().to_string();

    let (s, item) = call(
        &app,
        "POST",
        "/v1/factory/items",
        Some(json!({"repo": r, "title": "Fix login", "kind": "bug", "labels": ["urgent"]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{item}");
    assert_eq!(item["state"], "queued");
    assert_eq!(item["priority"], 0);
    let id = item["id"].as_str().unwrap().to_string();

    let (s, list) = call(
        &app,
        "GET",
        &format!("/v1/factory/items?state=queued&repo={r}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, none) = call(&app, "GET", "/v1/factory/items?state=shipped", None).await;
    assert!(none.as_array().unwrap().is_empty());
    let (s, _) = call(&app, "GET", "/v1/factory/items?state=nope", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, detail) = call(&app, "GET", &format!("/v1/factory/items/{id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(detail["item"]["title"], "Fix login");
    assert_eq!(detail["history"], json!([]));

    // Approving an item that is not in review does not fit its state.
    let (s, err) = call(
        &app,
        "POST",
        "/v1/factory/decision",
        Some(json!({"item": id, "decision": "approve"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(err["error"].as_str().unwrap().contains("cannot approve"));

    let (s, _) = call(&app, "GET", "/v1/factory/items/0000", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (_, st) = call(&app, "POST", "/v1/factory/pause", None).await;
    assert_eq!(st["paused"], true);
    let (s, err) = call(&app, "POST", &format!("/v1/factory/items/{id}/run"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(err["error"], "the factory is paused");
    let (_, st) = call(&app, "POST", "/v1/factory/resume", None).await;
    assert_eq!(st["paused"], false);
    assert_eq!(st["counts"]["queued"], 1);

    let (s, closed) = call(
        &app,
        "POST",
        &format!("/v1/factory/items/{id}/close"),
        Some(json!({"reason": "dup"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(closed["state"], "closed");

    let (s, lessons) = call(&app, "GET", &format!("/v1/factory/lessons?repo={r}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(lessons, json!([]));
}

#[tokio::test]
async fn events_stream_item_changes() {
    use futures_util::StreamExt;
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".agentscope")).unwrap();
    std::fs::write(repo.path().join(".agentscope/factory.yml"), "version: 1\n").unwrap();
    let f = Factory::with_store(
        FactoryStore::open_in_memory().unwrap(),
        repo.path().join("wt"),
    );
    let app = router(f);
    let resp = app
        .clone()
        .oneshot(
            Request::get("/v1/factory/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut body = resp.into_body().into_data_stream();
    let r = repo.path().to_string_lossy().to_string();
    call(
        &app,
        "POST",
        "/v1/factory/items",
        Some(json!({"repo": r, "title": "Live"})),
    )
    .await;
    let chunk = body.next().await.unwrap().unwrap();
    let text = String::from_utf8_lossy(&chunk);
    assert!(text.starts_with("event: item\ndata: "), "{text}");
    assert!(text.contains("\"title\":\"Live\""), "{text}");
}
