//! The factory's local HTTP API (docs/FACTORY.md section 10). The desktop app
//! mounts [`router`] on its ingest server, behind the same token.

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

use crate::item::ItemId;
use crate::lifecycle::ItemState;
use crate::service::{AddRequest, DecisionRequest, Factory, FactoryError};
use crate::store::StoreError;

impl IntoResponse for FactoryError {
    fn into_response(self) -> Response {
        use FactoryError as E;
        let status = match &self {
            E::Store(StoreError::NotFound(_)) | E::NoConfig(_) | E::NoRepo(_) => {
                StatusCode::NOT_FOUND
            }
            E::Store(StoreError::Transition(_))
            | E::Runner(_)
            | E::NotRunning(_)
            | E::Paused
            | E::Busy { .. }
            | E::QueueEmpty => StatusCode::CONFLICT,
            E::BadRequest(_) | E::Config { .. } => StatusCode::BAD_REQUEST,
            E::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (
            status,
            Json(serde_json::json!({ "error": self.to_string() })),
        )
            .into_response()
    }
}

type Api<T> = Result<Json<T>, FactoryError>;

#[derive(Deserialize)]
struct ListQuery {
    repo: Option<String>,
    /// Comma-separated states.
    state: Option<String>,
}

#[derive(Deserialize)]
struct RepoQuery {
    repo: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunBody {
    repo: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CloseBody {
    reason: Option<String>,
}

pub fn parse_states(s: Option<&str>) -> Result<Vec<ItemState>, FactoryError> {
    s.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            ItemState::parse(s)
                .ok_or_else(|| FactoryError::BadRequest(format!("unknown state {s}")))
        })
        .collect()
}

pub fn router(factory: Arc<Factory>) -> Router {
    Router::new()
        .route("/v1/factory/status", get(status))
        .route("/v1/factory/items", get(list).post(add))
        .route("/v1/factory/items/{id}", get(item))
        .route("/v1/factory/items/{id}/run", post(run_item))
        .route("/v1/factory/items/{id}/requeue", post(requeue))
        .route("/v1/factory/items/{id}/stop", post(stop))
        .route("/v1/factory/items/{id}/diff", get(diff))
        .route("/v1/factory/items/{id}/close", post(close))
        .route("/v1/factory/items/{id}/review", post(open_review))
        .route("/v1/factory/run", post(run_next))
        .route("/v1/factory/decision", post(decide))
        .route("/v1/factory/pause", post(pause))
        .route("/v1/factory/resume", post(resume))
        .route("/v1/factory/lessons", get(lessons))
        .route("/v1/factory/sync", get(last_sync).post(sync))
        .route("/v1/factory/events", get(events))
        .with_state(factory)
}

async fn status(State(f): State<Arc<Factory>>) -> Api<crate::service::Status> {
    Ok(Json(f.status()?))
}

async fn list(State(f): State<Arc<Factory>>, Query(q): Query<ListQuery>) -> Api<Vec<crate::Item>> {
    let states = parse_states(q.state.as_deref())?;
    let repo = q.repo.map(PathBuf::from);
    Ok(Json(f.list(repo.as_deref(), &states)?))
}

async fn add(
    State(f): State<Arc<Factory>>,
    Json(req): Json<AddRequest>,
) -> Result<(StatusCode, Json<crate::Item>), FactoryError> {
    Ok((StatusCode::CREATED, Json(f.add(req)?)))
}

async fn item(
    State(f): State<Arc<Factory>>,
    Path(id): Path<String>,
) -> Api<crate::service::ItemDetail> {
    Ok(Json(f.get(&ItemId(id))?))
}

async fn run_item(
    State(f): State<Arc<Factory>>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<crate::Item>), FactoryError> {
    Ok((
        StatusCode::ACCEPTED,
        Json(f.start(Some(&ItemId(id)), None)?),
    ))
}

async fn run_next(
    State(f): State<Arc<Factory>>,
    body: Option<Json<RunBody>>,
) -> Result<(StatusCode, Json<crate::Item>), FactoryError> {
    let repo = body.and_then(|b| b.0.repo).map(PathBuf::from);
    let repo = repo.ok_or_else(|| FactoryError::BadRequest("name the repo to run".into()))?;
    Ok((StatusCode::ACCEPTED, Json(f.start(None, Some(&repo))?)))
}

async fn requeue(State(f): State<Arc<Factory>>, Path(id): Path<String>) -> Api<crate::Item> {
    Ok(Json(f.requeue(&ItemId(id))?))
}

async fn stop(State(f): State<Arc<Factory>>, Path(id): Path<String>) -> Api<serde_json::Value> {
    f.stop(&ItemId(id))?;
    Ok(Json(serde_json::json!({ "stopping": true })))
}

async fn diff(
    State(f): State<Arc<Factory>>,
    Path(id): Path<String>,
) -> Result<String, FactoryError> {
    f.diff(&ItemId(id))
}

async fn close(
    State(f): State<Arc<Factory>>,
    Path(id): Path<String>,
    body: Option<Json<CloseBody>>,
) -> Api<crate::Item> {
    let reason = body
        .and_then(|b| b.0.reason)
        .unwrap_or_else(|| "closed by you".into());
    Ok(Json(f.close(&ItemId(id), reason)?))
}

async fn decide(
    State(f): State<Arc<Factory>>,
    Json(req): Json<DecisionRequest>,
) -> Api<crate::Item> {
    // Approve merges on the code host: blocking HTTP.
    let item = tokio::task::spawn_blocking(move || f.decide(req))
        .await
        .map_err(|e| FactoryError::BadRequest(format!("decision stopped: {e}")))??;
    Ok(Json(item))
}

/// Pushes the branch and opens (or updates) the item's PR.
async fn open_review(State(f): State<Arc<Factory>>, Path(id): Path<String>) -> Api<crate::Item> {
    let item = tokio::task::spawn_blocking(move || f.open_review(&ItemId(id)))
        .await
        .map_err(|e| FactoryError::BadRequest(format!("stopped: {e}")))??;
    Ok(Json(item))
}

async fn pause(State(f): State<Arc<Factory>>) -> Api<crate::service::Status> {
    f.set_paused(true);
    Ok(Json(f.status()?))
}

async fn resume(State(f): State<Arc<Factory>>) -> Api<crate::service::Status> {
    f.set_paused(false);
    Ok(Json(f.status()?))
}

async fn lessons(
    State(f): State<Arc<Factory>>,
    Query(q): Query<RepoQuery>,
) -> Api<Vec<crate::lessons::Lesson>> {
    Ok(Json(f.lessons(std::path::Path::new(&q.repo))?))
}

/// Every state change and loop step, as server-sent events named after the
/// progress type (`item`, `loop`, `try`).
async fn events(
    State(f): State<Arc<Factory>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = f.subscribe();
    let s = stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Ok(p) => {
                let name = match &p {
                    crate::runner::Progress::Item { .. } => "item",
                    crate::runner::Progress::Loop { .. } => "loop",
                    crate::runner::Progress::Try { .. } => "try",
                };
                let data = serde_json::to_string(&p).unwrap_or_default();
                Some((Ok(Event::default().event(name).data(data)), rx))
            }
            Err(RecvError::Lagged(n)) => {
                let ev = Event::default().event("lagged").data(n.to_string());
                Some((Ok(ev), rx))
            }
            Err(RecvError::Closed) => None,
        }
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

/// Reads the repo's GitHub and Jira sources now.
async fn sync(
    State(f): State<Arc<Factory>>,
    Json(q): Json<RepoQuery>,
) -> Api<crate::sources::SyncReport> {
    let report = tokio::task::spawn_blocking(move || f.sync_now(std::path::Path::new(&q.repo)))
        .await
        .map_err(|e| FactoryError::BadRequest(format!("sync stopped: {e}")))??;
    Ok(Json(report))
}

/// The last sync of the repo since the app started, or null.
async fn last_sync(
    State(f): State<Arc<Factory>>,
    Query(q): Query<RepoQuery>,
) -> Api<Option<crate::sources::SyncReport>> {
    Ok(Json(f.last_sync(std::path::Path::new(&q.repo))))
}
