//! The software factory in the app (docs/FACTORY.md): the repos the user
//! added, and commands for the Factory board. The same `Factory` also
//! serves the local API, so the CLI and the board see one queue.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentscope_factory::runner::Progress;
use agentscope_factory::service::{
    self, AddRequest, DecisionRequest, ItemDetail, RepoInfo, Status,
};
use agentscope_factory::sources::{SyncReport, UreqHttp};
use agentscope_factory::{Factory, Item, ItemId, ItemState};

use crate::factory_logins::{self, JiraSite, Keychain, LoginStore, SourceLoginsView};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager, State};
use tauri_specta::Event;

/// The factory, if its store opened.
pub struct FactoryState {
    pub factory: Option<Arc<Factory>>,
    repos_file: PathBuf,
    repos: Mutex<Vec<String>>,
    pub logins: Arc<LoginStore>,
}

impl FactoryState {
    pub fn open(data_dir: &Path) -> Self {
        let factory = match Factory::open(data_dir) {
            Ok(f) => Some(f),
            Err(err) => {
                tracing::error!(%err, "factory store failed to open");
                None
            }
        };
        let repos_file = data_dir.join("factory-repos.json");
        let repos = std::fs::read(&repos_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self::with_logins(
            factory,
            repos_file,
            repos,
            LoginStore::open(data_dir, Box::new(Keychain)),
        )
    }

    fn with_logins(
        factory: Option<Arc<Factory>>,
        repos_file: PathBuf,
        repos: Vec<String>,
        logins: LoginStore,
    ) -> Self {
        let logins = Arc::new(logins);
        if let Some(f) = &factory {
            let l = logins.clone();
            f.set_logins(Arc::new(move || l.logins()));
        }
        FactoryState {
            factory,
            repos_file,
            repos: Mutex::new(repos),
            logins,
        }
    }

    fn repo_list(&self) -> Vec<String> {
        self.repos.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn get(&self) -> Result<&Arc<Factory>, String> {
        self.factory.as_ref().ok_or_else(|| {
            "The factory store could not be opened. See Settings → Diagnostics.".into()
        })
    }

    fn save_repos(&self, repos: &[String]) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(repos).map_err(|e| e.to_string())?;
        let tmp = self.repos_file.with_extension("json.tmp");
        std::fs::write(&tmp, body)
            .and_then(|_| std::fs::rename(&tmp, &self.repos_file))
            .map_err(|e| format!("Could not save the repo list: {e}"))
    }
}

/// Emitted when an item changes or a loop does something. The board
/// refetches; loop steps are coalesced to a few per second.
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct FactoryChanged {
    pub item_id: Option<String>,
}

/// Emitted when an `agentscope://item/<id>` link asks to show an item.
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct OpenFactoryItem {
    pub item_id: String,
}

/// The item id in an `agentscope://item/<id>` link (docs/FACTORY.md 9).
/// Ids are ULIDs; anything else is ignored.
pub fn item_from_link(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("agentscope://item/")?;
    let id = rest.trim_end_matches('/');
    let ok = !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric());
    ok.then(|| id.to_string())
}

/// Shows the main window on the item a deep link names.
pub fn open_link(app: &AppHandle, url: &str) {
    let Some(item_id) = item_from_link(url) else {
        tracing::debug!(%url, "ignored deep link");
        return;
    };
    crate::show_main_window(app);
    let _ = OpenFactoryItem { item_id }.emit(app);
}

/// Forwards the factory's progress to the UI.
pub fn spawn_forwarder(app: AppHandle, factory: Arc<Factory>) {
    tauri::async_runtime::spawn(async move {
        let mut rx = factory.subscribe();
        let mut last_loop = Instant::now() - Duration::from_secs(1);
        loop {
            let p = match rx.recv().await {
                Ok(p) => p,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            let item_id = match &p {
                Progress::Item { item } => Some(item.id.0.clone()),
                Progress::Loop { item_id, .. } => {
                    if last_loop.elapsed() < Duration::from_millis(300) {
                        continue;
                    }
                    last_loop = Instant::now();
                    Some(item_id.0.clone())
                }
                Progress::Try { item_id, .. } => Some(item_id.0.clone()),
            };
            let _ = FactoryChanged { item_id }.emit(&app);
        }
    });
}

fn emit(app: &AppHandle, item_id: Option<&ItemId>) {
    let _ = FactoryChanged {
        item_id: item_id.map(|i| i.0.clone()),
    }
    .emit(app);
}

/// The repos on the board, in the order they were added.
#[tauri::command]
#[specta::specta]
pub fn factory_repos(state: State<'_, FactoryState>) -> Vec<RepoInfo> {
    let repos = state
        .repos
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    repos
        .iter()
        .map(|r| service::repo_info(Path::new(r)))
        .collect()
}

/// Asks for a folder and adds it to the board. `None` when cancelled.
#[tauri::command]
#[specta::specta]
pub async fn factory_pick_repo(app: AppHandle) -> Result<Option<RepoInfo>, String> {
    use tauri_plugin_dialog::DialogExt;
    let dialog = app.dialog().file().set_title("Add a repo to the factory");
    let picked = tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_folder())
        .await
        .map_err(|e| e.to_string())?;
    let Some(path) = picked else { return Ok(None) };
    let path = path.into_path().map_err(|e| e.to_string())?;
    let state = app.state::<FactoryState>();
    add_repo(&state, &path).map(Some)
}

fn add_repo(state: &FactoryState, path: &Path) -> Result<RepoInfo, String> {
    let info = service::repo_info(path);
    if !info.is_git {
        return Err(format!(
            "{} is not the top folder of a git repo. Pick the folder that holds .git.",
            path.display()
        ));
    }
    let mut repos = state.repos.lock().unwrap_or_else(|e| e.into_inner());
    if !repos.contains(&info.path) {
        repos.push(info.path.clone());
        state.save_repos(&repos)?;
    }
    Ok(info)
}

/// Takes a repo off the board. Its items stay in the store.
#[tauri::command]
#[specta::specta]
pub fn factory_remove_repo(state: State<'_, FactoryState>, path: String) -> Result<(), String> {
    let mut repos = state.repos.lock().unwrap_or_else(|e| e.into_inner());
    repos.retain(|r| r != &path);
    state.save_repos(&repos)
}

/// Writes the starter `.agentscope/factory.yml` into a repo.
#[tauri::command]
#[specta::specta]
pub fn factory_init_repo(path: String) -> Result<RepoInfo, String> {
    service::init_repo(Path::new(&path)).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn factory_status(state: State<'_, FactoryState>) -> Result<Status, String> {
    state.get()?.status().map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn factory_set_paused(
    app: AppHandle,
    state: State<'_, FactoryState>,
    paused: bool,
) -> Result<(), String> {
    state.get()?.set_paused(paused);
    emit(&app, None);
    Ok(())
}

/// Items of `repo`, or of every repo, in queue order. Closed items are left
/// out unless `closed`.
#[tauri::command]
#[specta::specta]
pub fn factory_items(
    state: State<'_, FactoryState>,
    repo: Option<String>,
    closed: bool,
) -> Result<Vec<Item>, String> {
    let items = state
        .get()?
        .list(repo.as_deref().map(Path::new), &[])
        .map_err(|e| e.to_string())?;
    Ok(items
        .into_iter()
        .filter(|i| closed || i.state != ItemState::Closed)
        .collect())
}

#[tauri::command]
#[specta::specta]
pub fn factory_item(state: State<'_, FactoryState>, id: String) -> Result<ItemDetail, String> {
    state.get()?.get(&ItemId(id)).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn factory_diff(state: State<'_, FactoryState>, id: String) -> Result<String, String> {
    state.get()?.diff(&ItemId(id)).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn factory_add(
    app: AppHandle,
    state: State<'_, FactoryState>,
    req: AddRequest,
) -> Result<Item, String> {
    let item = state.get()?.add(req).map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

/// Starts a loop on `id`, or on the next queued item of `repo`.
#[tauri::command]
#[specta::specta]
pub fn factory_run(
    app: AppHandle,
    state: State<'_, FactoryState>,
    id: Option<String>,
    repo: Option<String>,
) -> Result<Item, String> {
    let id = id.map(ItemId);
    let item = state
        .get()?
        .start(id.as_ref(), repo.as_deref().map(Path::new))
        .map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

#[tauri::command]
#[specta::specta]
pub fn factory_stop(state: State<'_, FactoryState>, id: String) -> Result<(), String> {
    state.get()?.stop(&ItemId(id)).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn factory_decide(app: AppHandle, req: DecisionRequest) -> Result<Item, String> {
    let factory = app.state::<FactoryState>().get()?.clone();
    // Approve merges on GitHub, so keep it off the UI thread.
    let item = tauri::async_runtime::spawn_blocking(move || factory.decide(req))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

/// Pushes the branch and opens the PR again, after fixing what stopped it.
#[tauri::command]
#[specta::specta]
pub async fn factory_open_review(app: AppHandle, id: String) -> Result<Item, String> {
    let factory = app.state::<FactoryState>().get()?.clone();
    let item = tauri::async_runtime::spawn_blocking(move || factory.open_review(&ItemId(id)))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

#[tauri::command]
#[specta::specta]
pub fn factory_requeue(
    app: AppHandle,
    state: State<'_, FactoryState>,
    id: String,
) -> Result<Item, String> {
    let item = state
        .get()?
        .requeue(&ItemId(id))
        .map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

#[tauri::command]
#[specta::specta]
pub fn factory_close(
    app: AppHandle,
    state: State<'_, FactoryState>,
    id: String,
) -> Result<Item, String> {
    let item = state
        .get()?
        .close(&ItemId(id), "closed by you".into())
        .map_err(|e| e.to_string())?;
    emit(&app, Some(&item.id));
    Ok(item)
}

#[tauri::command]
#[specta::specta]
pub fn factory_lessons(
    state: State<'_, FactoryState>,
    repo: String,
) -> Result<Vec<agentscope_factory::lessons::Lesson>, String> {
    state
        .get()?
        .lessons(Path::new(&repo))
        .map_err(|e| e.to_string())
}

/// Reads each repo's GitHub and Jira sources every `queue.poll_minutes`.
/// A failing source is shown on the board and retried next round.
pub fn spawn_poller(app: AppHandle, factory: Arc<Factory>) {
    std::thread::Builder::new()
        .name("factory-poll".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(30));
            let repos = app.state::<FactoryState>().repo_list();
            for repo in repos {
                let info = service::repo_info(Path::new(&repo));
                let Some(cfg) = info.config else { continue };
                if cfg.sources.iter().all(|s| s == "App") {
                    continue;
                }
                let every = chrono::Duration::minutes(cfg.poll_minutes.max(1) as i64);
                let due = factory
                    .last_sync(Path::new(&repo))
                    .is_none_or(|r| chrono::Utc::now() - r.at >= every);
                if due {
                    if let Err(err) = factory.sync_now(Path::new(&repo)) {
                        tracing::warn!(%err, %repo, "factory poll failed");
                    }
                    emit(&app, None);
                }
            }
        })
        .expect("spawn factory poller");
}

/// Reads the repo's GitHub and Jira sources now.
#[tauri::command]
#[specta::specta]
pub async fn factory_sync(app: AppHandle, repo: String) -> Result<SyncReport, String> {
    let factory = app.state::<FactoryState>().get()?.clone();
    let report = tauri::async_runtime::spawn_blocking(move || factory.sync_now(Path::new(&repo)))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    emit(&app, None);
    Ok(report)
}

/// The last sync of each repo since the app started.
#[tauri::command]
#[specta::specta]
pub fn factory_syncs(state: State<'_, FactoryState>) -> Vec<SyncReport> {
    let Some(f) = state.factory.as_ref() else {
        return Vec::new();
    };
    state
        .repo_list()
        .iter()
        .filter_map(|r| f.last_sync(Path::new(r)))
        .collect()
}

#[tauri::command]
#[specta::specta]
pub async fn factory_source_logins(app: AppHandle) -> SourceLoginsView {
    let logins = app.state::<FactoryState>().logins.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cli = agentscope_factory::sources::gh_token().is_some();
        logins.view(cli)
    })
    .await
    .unwrap_or(SourceLoginsView {
        github_token: false,
        github_cli: false,
        jira: Vec::new(),
        gitlab: Vec::new(),
    })
}

/// Saves a GitHub token in the keychain; an empty token forgets it.
#[tauri::command]
#[specta::specta]
pub fn factory_set_github_token(
    state: State<'_, FactoryState>,
    token: String,
) -> Result<(), String> {
    state.logins.set_github(&token)
}

/// Checks a Jira Cloud login, then saves it (token in the keychain).
#[tauri::command]
#[specta::specta]
pub async fn factory_set_jira_login(
    app: AppHandle,
    site: String,
    email: String,
    token: String,
) -> Result<String, String> {
    let logins = app.state::<FactoryState>().logins.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let who = factory_logins::test_jira(&UreqHttp::default(), &site, &email, &token)?;
        let saved: JiraSite = logins.set_jira(&site, &email, &token)?;
        tracing::info!(site = %saved.site, "jira login saved");
        Ok(who)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[specta::specta]
pub fn factory_remove_jira_login(
    state: State<'_, FactoryState>,
    site: String,
) -> Result<(), String> {
    state.logins.remove_jira(&site)
}

/// Checks a GitLab token, then saves it for that server (token in the
/// keychain). Returns who it signs in as.
#[tauri::command]
#[specta::specta]
pub async fn factory_set_gitlab_login(
    app: AppHandle,
    server: String,
    token: String,
) -> Result<String, String> {
    let logins = app.state::<FactoryState>().logins.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let who = factory_logins::test_gitlab(&UreqHttp::default(), &server, &token)?;
        let saved = logins.set_gitlab(&server, &token)?;
        tracing::info!(server = %saved, "gitlab login saved");
        Ok(who)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[specta::specta]
pub fn factory_remove_gitlab_login(
    state: State<'_, FactoryState>,
    server: String,
) -> Result<(), String> {
    state.logins.remove_gitlab(&server)
}

/// Opens a review, issue or Merge Flow link outside the app. Only web and
/// Merge Flow links: nothing else a page could hand us.
#[tauri::command]
#[specta::specta]
pub fn open_external(url: String) -> Result<(), String> {
    let ok = url.starts_with("https://") || url.starts_with("mergeflow://");
    if !ok {
        return Err("Only https and Merge Flow links can be opened.".into());
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_links_name_items() {
        assert_eq!(
            item_from_link("agentscope://item/01JF8Z3K2M9Q7R/").as_deref(),
            Some("01JF8Z3K2M9Q7R")
        );
        assert_eq!(item_from_link("agentscope://item/../etc"), None);
        assert_eq!(item_from_link("agentscope://item/"), None);
        assert_eq!(item_from_link("https://item/01JF"), None);
    }

    #[test]
    fn repos_persist_and_must_be_git() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let state = FactoryState::open(data.path());
        assert!(add_repo(&state, repo.path())
            .unwrap_err()
            .contains("not the top folder"));
        std::fs::create_dir(repo.path().join(".git")).unwrap();
        let info = add_repo(&state, repo.path()).unwrap();
        assert!(info.config.is_none());
        add_repo(&state, repo.path()).unwrap();
        let again = FactoryState::open(data.path());
        assert_eq!(*again.repos.lock().unwrap(), vec![info.path]);
    }
}
