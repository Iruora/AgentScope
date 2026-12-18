//! The factory as one object the local API, the CLI and the desktop app
//! share (docs/FACTORY.md section 10).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::attempt::TryReport;
use crate::config::Source;
use crate::item::{priority_of, Item, ItemId, ItemKind, NewItem, SourceKind};
use crate::lessons::{self, Lesson};
use crate::lifecycle::{ItemEvent, ItemState};
use crate::review;
use crate::runner::{Progress, Runner, RunnerError};
use crate::sources::{self, Http, SourceLogins, SourceSync, SyncReport};
use crate::store::{FactoryStore, StoreError, StoredEvent};
use crate::stream::LoopEvent;
use crate::{ConfigError, FactoryConfig, CONFIG_PATH, STARTER_CONFIG};

/// The store file in the data dir, separate from the agents database.
pub const STORE_FILE: &str = "factory.sqlite";

#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error("{path}: {source}")]
    Config { path: String, source: ConfigError },
    #[error("{0} has no .agentscope/factory.yml; run `agentscope factory init` there first")]
    NoConfig(String),
    #[error("{0} is not a folder")]
    NoRepo(String),
    #[error("the factory is paused")]
    Paused,
    #[error("{running} of {max} loops already run for this repo (loops.max_parallel)")]
    Busy { running: u32, max: u32 },
    #[error("nothing is queued for this repo")]
    QueueEmpty,
    #[error("{0} is not looping in this app")]
    NotRunning(String),
    #[error("{0}")]
    BadRequest(String),
}

/// How many loop steps an item keeps for the live view.
const ACTIVITY_KEPT: usize = 60;

/// What a loop run by this process did, for the live view and review. Kept
/// in memory until the app restarts.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LiveLoop {
    pub started_at: DateTime<Utc>,
    /// The latest steps, oldest first (tool calls, messages, finish).
    pub activity: Vec<LoopEvent>,
    pub tries: Vec<TryRecord>,
    pub spent_usd: f64,
    /// A loop thread is working on it right now.
    pub running: bool,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TryRecord {
    pub number: u32,
    pub report: TryReport,
}

/// The parts of a repo's `factory.yml` the app shows.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepoConfig {
    pub harness: String,
    pub model: Option<String>,
    pub max_parallel: u32,
    pub max_tries: u32,
    pub time_limit_minutes: u32,
    pub budget_usd_per_item: f64,
    pub daily_usd: f64,
    pub base_branch: String,
    pub edit: Vec<String>,
    pub deny: Vec<String>,
    pub allow_network: bool,
    pub verify: Vec<String>,
    /// Where work comes from, for people: "App", "GitHub issues labelled factory".
    pub sources: Vec<String>,
    pub poll_minutes: u32,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepoInfo {
    /// The repo key: the canonical path of its root.
    pub path: String,
    pub name: String,
    pub is_git: bool,
    pub config: Option<RepoConfig>,
    /// Why `factory.yml` could not be read, when it exists but is wrong.
    pub config_error: Option<String>,
}

/// What the app shows about a repo (it need not have a factory yet).
pub fn repo_info(repo: &Path) -> RepoInfo {
    let path = repo_key(repo).unwrap_or_else(|_| repo.display().to_string());
    let root = Path::new(&path);
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    let is_git = root.join(".git").exists();
    let (config, config_error) = if root.join(CONFIG_PATH).exists() {
        match load_config(root) {
            Ok(c) => (
                Some(RepoConfig {
                    harness: match c.loops.harness {
                        crate::config::Harness::ClaudeCode => "claude-code".into(),
                        crate::config::Harness::Codex => "codex".into(),
                    },
                    model: c.loops.model.clone(),
                    max_parallel: c.loops.max_parallel,
                    max_tries: c.loops.max_tries,
                    time_limit_minutes: c.loops.time_limit_minutes,
                    budget_usd_per_item: c.loops.budget_usd_per_item,
                    daily_usd: c.budget.daily_usd,
                    base_branch: c.code_host.base_branch.clone(),
                    edit: c.walls.edit.clone(),
                    deny: c.walls.effective_deny(),
                    allow_network: c.walls.allow_network,
                    verify: c.verify.commands.iter().map(|v| v.run.clone()).collect(),
                    sources: c.queue.sources.iter().map(source_name).collect(),
                    poll_minutes: c.queue.poll_minutes,
                }),
                None,
            ),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    RepoInfo {
        path,
        name,
        is_git,
        config,
        config_error,
    }
}

/// Writes the starter `factory.yml` into `repo`, unless one exists.
pub fn init_repo(repo: &Path) -> Result<RepoInfo, FactoryError> {
    let root = PathBuf::from(repo_key(repo)?);
    let path = root.join(CONFIG_PATH);
    if path.exists() {
        return Err(FactoryError::BadRequest(format!(
            "{} already exists",
            path.display()
        )));
    }
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().expect("has a parent"))?;
        std::fs::write(&path, STARTER_CONFIG)
    };
    write()
        .map_err(|e| FactoryError::BadRequest(format!("cannot write {}: {e}", path.display())))?;
    Ok(repo_info(&root))
}

/// What `agentscope factory add` and `POST /v1/factory/items` take.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AddRequest {
    pub repo: String,
    pub title: String,
    pub body: String,
    pub kind: Option<ItemKind>,
    pub acceptance: Vec<String>,
    pub labels: Vec<String>,
    pub link: Option<String>,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approve,
    Changes,
    Reject,
}

/// A person's answer at the review gate (`POST /v1/factory/decision`).
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub item: ItemId,
    pub decision: DecisionKind,
    #[serde(default)]
    pub note: Option<String>,
    /// Who decided, such as a name or "mergeflow". Defaults to "you".
    #[serde(default)]
    pub by: Option<String>,
    /// For `reject`: send the item back to the queue instead of closing it.
    #[serde(default)]
    pub requeue: bool,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub paused: bool,
    /// Item count per state, over every repo.
    pub counts: BTreeMap<ItemState, u32>,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemDetail {
    pub item: Item,
    pub history: Vec<StoredEvent>,
    /// Where the loop works, once it has started.
    pub worktree: Option<String>,
    /// What a loop in this process did, if one ran since the app started.
    pub live: Option<LiveLoop>,
}

pub struct Factory {
    store: Mutex<FactoryStore>,
    worktrees_dir: PathBuf,
    paused: AtomicBool,
    tx: broadcast::Sender<Progress>,
    live: Mutex<HashMap<ItemId, LiveLoop>>,
    stops: Mutex<HashMap<ItemId, Arc<AtomicBool>>>,
    syncs: Mutex<HashMap<String, SyncReport>>,
    logins: Mutex<Option<LoginProvider>>,
    http: Mutex<Option<Arc<dyn Http>>>,
}

/// Where [`Factory::sync_now`] gets source logins (the desktop app reads
/// the OS keychain). Without one, [`SourceLogins::from_env`] is used.
pub type LoginProvider = Arc<dyn Fn() -> SourceLogins + Send + Sync>;

fn cfg_jira<'a>(
    cfg: &'a FactoryConfig,
    pick: fn(&'a crate::config::JiraSource) -> &'a String,
) -> String {
    cfg.queue
        .sources
        .iter()
        .find_map(|s| match s {
            Source::Jira(j) => Some(pick(j).clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn cfg_jira_in_progress(cfg: &FactoryConfig) -> String {
    cfg_jira(cfg, |j| &j.statuses.in_progress)
}

fn cfg_jira_in_review(cfg: &FactoryConfig) -> String {
    cfg_jira(cfg, |j| &j.statuses.in_review)
}

/// "pull request" or "merge request" for the repo's code host.
fn request_word(cfg: &FactoryConfig) -> &'static str {
    match cfg.code_host.kind {
        crate::config::CodeHostKind::Github => "pull request",
        crate::config::CodeHostKind::Gitlab => "merge request",
    }
}

fn host_name(host: &crate::host::Host) -> String {
    match host {
        crate::host::Host::Github { .. } => "GitHub".into(),
        crate::host::Host::Gitlab { .. } => format!("GitLab ({})", host.domain()),
    }
}

/// The GitLab project of `repo` for GitLab issue sources: the code host's
/// server when it is GitLab, else the origin's own host.
fn gitlab_host(repo: &Path, cfg: &FactoryConfig) -> Result<crate::host::Host, String> {
    let mut code_host = cfg.code_host.clone();
    if code_host.kind != crate::config::CodeHostKind::Gitlab {
        code_host.kind = crate::config::CodeHostKind::Gitlab;
        code_host.url = None;
    }
    crate::host::detect(repo, &code_host)
}

fn cfg_jira_done(cfg: &FactoryConfig) -> String {
    cfg_jira(cfg, |j| &j.statuses.done)
}

/// A source as people read it.
pub fn source_name(s: &Source) -> String {
    match s {
        Source::App => "App".into(),
        Source::Github { label } => format!("GitHub issues labelled {label}"),
        Source::Gitlab { label } => format!("GitLab issues labelled {label}"),
        Source::Jira(j) => format!(
            "Jira {}",
            j.site.trim_end_matches('/').trim_start_matches("https://")
        ),
    }
}

/// The repo key items are stored under: the canonical path of its root.
pub fn repo_key(repo: &Path) -> Result<String, FactoryError> {
    let p = std::fs::canonicalize(repo)
        .map_err(|_| FactoryError::NoRepo(repo.display().to_string()))?;
    if !p.is_dir() {
        return Err(FactoryError::NoRepo(repo.display().to_string()));
    }
    Ok(p.to_string_lossy().into_owned())
}

/// Reads `<repo>/.agentscope/factory.yml`.
pub fn load_config(repo: &Path) -> Result<FactoryConfig, FactoryError> {
    let path = repo.join(CONFIG_PATH);
    let text = std::fs::read_to_string(&path)
        .map_err(|_| FactoryError::NoConfig(repo.display().to_string()))?;
    FactoryConfig::parse(&text).map_err(|source| FactoryError::Config {
        path: path.display().to_string(),
        source,
    })
}

impl Factory {
    /// Opens the factory kept in `data_dir`.
    pub fn open(data_dir: &Path) -> Result<Arc<Self>, FactoryError> {
        std::fs::create_dir_all(data_dir).map_err(|e| {
            FactoryError::BadRequest(format!("cannot create {}: {e}", data_dir.display()))
        })?;
        let store = FactoryStore::open(&data_dir.join(STORE_FILE))?;
        Ok(Self::with_store(
            store,
            data_dir.join("factory").join("worktrees"),
        ))
    }

    pub fn with_store(store: FactoryStore, worktrees_dir: PathBuf) -> Arc<Self> {
        let (tx, _) = broadcast::channel(1024);
        Arc::new(Factory {
            store: Mutex::new(store),
            worktrees_dir,
            paused: AtomicBool::new(false),
            tx,
            live: Mutex::new(HashMap::new()),
            stops: Mutex::new(HashMap::new()),
            syncs: Mutex::new(HashMap::new()),
            logins: Mutex::new(None),
            http: Mutex::new(None),
        })
    }

    fn store(&self) -> std::sync::MutexGuard<'_, FactoryStore> {
        self.store.lock().expect("factory store lock")
    }

    /// Live progress of every loop this process runs.
    pub fn subscribe(&self) -> broadcast::Receiver<Progress> {
        self.tx.subscribe()
    }

    fn publish(&self, item: &Item) {
        let _ = self.tx.send(Progress::Item { item: item.clone() });
    }

    pub fn add(&self, req: AddRequest) -> Result<Item, FactoryError> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err(FactoryError::BadRequest("an item needs a title".into()));
        }
        let repo = repo_key(Path::new(&req.repo))?;
        let cfg = load_config(Path::new(&repo))?;
        let priority = priority_of(&req.labels, &cfg.queue.priority_labels);
        let item = self.store().add(
            &repo,
            NewItem {
                source: SourceKind::App,
                source_ref: String::new(),
                title: title.to_string(),
                kind: req.kind.unwrap_or(ItemKind::Ask),
                body: req.body,
                acceptance: req.acceptance,
                labels: req.labels,
                link: req.link,
            },
            priority,
        )?;
        self.publish(&item);
        Ok(item)
    }

    /// Reads every source of `repo` once: adds new issues, refreshes queued
    /// ones and closes queued ones that left the source. A failing source
    /// is reported and changes nothing; the others still sync.
    pub fn sync(
        &self,
        repo: &Path,
        logins: &SourceLogins,
        http: &dyn Http,
    ) -> Result<SyncReport, FactoryError> {
        let key = repo_key(repo)?;
        let cfg = load_config(Path::new(&key))?;
        let mut report = SyncReport {
            repo: key.clone(),
            at: Utc::now(),
            sources: Vec::new(),
        };
        for src in &cfg.queue.sources {
            let (kind, fetched) = match src {
                Source::App => continue,
                Source::Github { label } => (
                    SourceKind::Github,
                    sources::github_slug(Path::new(&key))
                        .ok_or_else(|| "the repo's origin is not on github.com".to_string())
                        .and_then(|slug| {
                            sources::fetch_github(
                                http,
                                &slug,
                                label,
                                logins.github_token.as_deref(),
                            )
                        }),
                ),
                Source::Gitlab { label } => (
                    SourceKind::Gitlab,
                    gitlab_host(Path::new(&key), &cfg).and_then(|host| match &host {
                        crate::host::Host::Gitlab { base, project } => sources::fetch_gitlab(
                            http,
                            base,
                            project,
                            label,
                            logins.token_for(&host).as_deref(),
                        ),
                        crate::host::Host::Github { .. } => unreachable!(),
                    }),
                ),
                Source::Jira(j) => (
                    SourceKind::Jira,
                    sources::fetch_jira(http, j, logins.jira_for(&j.site)),
                ),
            };
            let mut line = SourceSync {
                source: kind,
                name: source_name(src),
                added: 0,
                updated: 0,
                closed: 0,
                error: None,
            };
            match fetched {
                Err(e) => {
                    tracing::warn!(source = %line.name, "factory sync failed: {e}");
                    line.error = Some(e);
                }
                Ok(items) => self.merge(&key, &cfg, kind, items, &mut line)?,
            }
            report.sources.push(line);
        }
        self.syncs
            .lock()
            .expect("syncs lock")
            .insert(key, report.clone());
        Ok(report)
    }

    fn merge(
        &self,
        repo: &str,
        cfg: &FactoryConfig,
        kind: SourceKind,
        items: Vec<NewItem>,
        line: &mut SourceSync,
    ) -> Result<(), FactoryError> {
        let seen: std::collections::HashSet<String> =
            items.iter().map(|i| i.source_ref.clone()).collect();
        let mut changed = Vec::new();
        {
            let mut store = self.store();
            for new in items {
                if new.title.is_empty() || new.source_ref.is_empty() {
                    continue;
                }
                let before = store
                    .list(repo, &[ItemState::Queued])?
                    .into_iter()
                    .find(|i| i.source == kind && i.source_ref == new.source_ref);
                let priority = priority_of(&new.labels, &cfg.queue.priority_labels);
                let (item, added) = store.upsert(repo, new, priority)?;
                if added {
                    line.added += 1;
                    changed.push(item);
                } else if before.is_some_and(|b| {
                    b.updated_at != item.updated_at
                        || b.title != item.title
                        || b.body != item.body
                        || b.acceptance != item.acceptance
                        || b.labels != item.labels
                        || b.priority != item.priority
                }) {
                    line.updated += 1;
                    changed.push(item);
                }
            }
            for gone in store
                .list(repo, &[ItemState::Queued])?
                .into_iter()
                .filter(|i| i.source == kind && !seen.contains(&i.source_ref))
            {
                let item = store.apply(
                    &gone.id,
                    &ItemEvent::Close {
                        reason: "closed or unlabelled at the source".into(),
                    },
                    cfg.loops.max_tries,
                )?;
                line.closed += 1;
                changed.push(item);
            }
        }
        for item in &changed {
            self.publish(item);
        }
        Ok(())
    }

    pub fn set_logins(&self, provider: LoginProvider) {
        *self.logins.lock().expect("logins lock") = Some(provider);
    }

    /// Replaces HTTPS for GitHub and Jira calls (tests).
    pub fn set_http(&self, http: Arc<dyn Http>) {
        *self.http.lock().expect("http lock") = Some(http);
    }

    fn http(&self) -> Arc<dyn Http> {
        self.http
            .lock()
            .expect("http lock")
            .clone()
            .unwrap_or_else(|| Arc::new(sources::UreqHttp::default()))
    }

    fn source_logins(&self) -> SourceLogins {
        let provider = self.logins.lock().expect("logins lock").clone();
        provider.map(|p| p()).unwrap_or_else(SourceLogins::from_env)
    }

    /// [`Factory::sync`] with the host's logins. Blocks.
    pub fn sync_now(&self, repo: &Path) -> Result<SyncReport, FactoryError> {
        self.sync(repo, &self.source_logins(), self.http().as_ref())
    }

    /// The last sync of `repo` in this process, if any.
    pub fn last_sync(&self, repo: &Path) -> Option<SyncReport> {
        let key = repo_key(repo).ok()?;
        self.syncs.lock().expect("syncs lock").get(&key).cloned()
    }

    pub fn list(
        &self,
        repo: Option<&Path>,
        states: &[ItemState],
    ) -> Result<Vec<Item>, FactoryError> {
        Ok(match repo {
            Some(r) => self.store().list(&repo_key(r)?, states)?,
            None => self.store().list_all(states)?,
        })
    }

    pub fn get(&self, id: &ItemId) -> Result<ItemDetail, FactoryError> {
        let store = self.store();
        let item = store.get(id)?;
        let history = store.events(id)?;
        let wt = self.worktrees_dir.join(id.as_str());
        drop(store);
        Ok(ItemDetail {
            item,
            history,
            worktree: wt.exists().then(|| wt.display().to_string()),
            live: self.live.lock().expect("live lock").get(id).cloned(),
        })
    }

    pub fn status(&self) -> Result<Status, FactoryError> {
        let mut counts = BTreeMap::new();
        for item in self.store().list_all(&[])? {
            *counts.entry(item.state).or_insert(0) += 1;
        }
        Ok(Status {
            paused: self.paused.load(Ordering::SeqCst),
            counts,
        })
    }

    /// While paused, no new loop starts; running loops finish.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn lessons(&self, repo: &Path) -> Result<Vec<Lesson>, FactoryError> {
        let cfg = load_config(repo)?;
        Ok(lessons::load(
            repo,
            &cfg,
            cfg.brain.lessons_per_loop as usize,
        ))
    }

    fn apply(&self, id: &ItemId, ev: ItemEvent) -> Result<Item, FactoryError> {
        let item = self.store().get(id)?;
        let max = load_config(Path::new(&item.repo))
            .map(|c| c.loops.max_tries)
            .unwrap_or(3);
        let item = self.store().apply(id, &ev, max)?;
        self.publish(&item);
        Ok(item)
    }

    /// Stops the loop working on `id` in this process. The item then needs
    /// you.
    pub fn stop(&self, id: &ItemId) -> Result<(), FactoryError> {
        match self.stops.lock().expect("stops lock").get(id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }
            None => Err(FactoryError::NotRunning(id.0.clone())),
        }
    }

    /// The change on the item's branch against the base branch, as a unified
    /// diff (cut at 400 KB).
    pub fn diff(&self, id: &ItemId) -> Result<String, FactoryError> {
        let item = self.store().get(id)?;
        let wt = self.worktrees_dir.join(id.as_str());
        if !wt.exists() {
            return Ok(String::new());
        }
        let base = load_config(Path::new(&item.repo))
            .map(|c| c.code_host.base_branch)
            .unwrap_or_else(|_| "main".into());
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["diff", "--no-color", &format!("{base}...HEAD")])
            .output()
            .map_err(|e| FactoryError::BadRequest(format!("could not run git: {e}")))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        const MAX: usize = 400 * 1024;
        if text.len() > MAX {
            let cut = (0..=MAX)
                .rev()
                .find(|i| text.is_char_boundary(*i))
                .unwrap_or(0);
            text.truncate(cut);
            text.push_str("\n[diff cut at 400 KB]\n");
        }
        Ok(text)
    }

    pub fn decide(&self, req: DecisionRequest) -> Result<Item, FactoryError> {
        let by = req.by.clone().unwrap_or_else(|| "you".into());
        let note = req.note.clone().filter(|n| !n.trim().is_empty());
        let ev = match req.decision {
            DecisionKind::Approve => ItemEvent::Approve { note, by },
            DecisionKind::Changes => ItemEvent::RequestChanges {
                note: note.ok_or_else(|| {
                    FactoryError::BadRequest("say what should change (note)".into())
                })?,
                by,
            },
            DecisionKind::Reject => ItemEvent::Reject {
                note: note.clone(),
                by,
                requeue: req.requeue,
            },
        };
        let item = self.apply(&req.item, ev)?;
        // The code host and the source follow the decision. Blocks for the
        // merge, so callers on a UI thread should run this off it.
        let cfg = load_config(Path::new(&item.repo))?;
        Ok(match req.decision {
            DecisionKind::Approve => self.merge_pr(&item, &cfg),
            kind => {
                self.tell_review(&item, &cfg, kind, req.note.as_deref(), req.requeue);
                item
            }
        })
    }

    /// Opens (or updates) the item's pull request after a passing loop and
    /// tells the source. Leaves a note on the item when it cannot.
    pub fn open_review(&self, id: &ItemId) -> Result<Item, FactoryError> {
        let item = self.store().get(id)?;
        let cfg = load_config(Path::new(&item.repo))?;
        let branch = crate::runner::item_branch(&cfg, &item);
        let opened = self.try_open_review(&item, &cfg, &branch);
        let item = match opened {
            Ok(url) => {
                let item = self.store().set_review(id, Some(&url), None)?;
                self.jira(
                    &item,
                    &cfg,
                    Some(&cfg_jira_in_review(&cfg)),
                    Some(format!(
                        "AgentScope opened a {} for this issue: {url}",
                        request_word(&cfg)
                    )),
                );
                item
            }
            Err(note) => {
                tracing::warn!(item = %id, "no review opened: {note}");
                self.store().set_review(id, None, Some(&note))?
            }
        };
        self.publish(&item);
        Ok(item)
    }

    fn try_open_review(
        &self,
        item: &Item,
        cfg: &FactoryConfig,
        branch: &str,
    ) -> Result<String, String> {
        let on_branch = format!("The change is on branch {branch}.");
        let repo = Path::new(&item.repo);
        let host = crate::host::detect(repo, &cfg.code_host)
            .map_err(|e| format!("No {} was opened: {e}. {on_branch}", request_word(cfg)))?;
        let token = self.source_logins().token_for(&host).ok_or_else(|| match &host {
            crate::host::Host::Github { .. } => format!("No GitHub login: sign in with gh or save a token in Settings, then open the PR again. {on_branch}"),
            crate::host::Host::Gitlab { .. } => format!(
                "No GitLab login for {}: save a token in Settings, then open the merge request again. {on_branch}",
                host.domain()
            ),
        })?;
        review::push_branch(repo, branch)?;
        let live = self.live.lock().expect("live lock").get(&item.id).cloned();
        let last = live
            .as_ref()
            .and_then(|l| l.tries.last())
            .map(|t| &t.report);
        let facts = review::ReviewFacts {
            max_tries: cfg.loops.max_tries,
            checks_passed: last.map_or(0, |r| r.checks.iter().filter(|c| c.passed).count()),
            checks_total: last.map_or(0, |r| r.checks.len()),
            cost_usd: live.map_or(0.0, |l| l.spent_usd),
            harness: match cfg.loops.harness {
                crate::config::Harness::ClaudeCode => "claude-code".into(),
                crate::config::Harness::Codex => "codex".into(),
            },
        };
        let req = review::PrRequest {
            head: branch,
            base: &cfg.code_host.base_branch,
            title: review::pr_title(item),
            body: review::pr_body(item, review::host_path(&host), &facts),
            draft: cfg.code_host.draft,
            labels: &cfg.code_host.labels,
        };
        review::open_request(self.http().as_ref(), &host, &token, &req).map(|pr| pr.url)
    }

    /// Squash-merges the item's PR after an approve: shipped, or needs you
    /// with the reason.
    fn merge_pr(&self, item: &Item, cfg: &FactoryConfig) -> Item {
        let result = (|| {
            let url = item
                .review_url
                .as_deref()
                .ok_or("nothing was opened for review, so there is nothing to merge; merge the branch yourself, then close the item")?;
            let host = crate::host::detect(Path::new(&item.repo), &cfg.code_host)?;
            let number = review::pr_number(url)
                .ok_or_else(|| format!("the review link is not a {}", host.request_word()))?;
            let token = self
                .source_logins()
                .token_for(&host)
                .ok_or_else(|| format!("no {} login to merge with", host_name(&host)))?;
            review::merge_request(self.http().as_ref(), &host, &token, number, &item.title)
                .map(|_| url.to_string())
                .map_err(|e| e.to_string())
        })();
        let (event, note) = match &result {
            Ok(_) => (ItemEvent::MergeSucceeded, None),
            Err(reason) => (
                ItemEvent::MergeFailed {
                    reason: reason.clone(),
                },
                Some(format!("Merge failed: {reason}")),
            ),
        };
        let mut out = self.apply(&item.id, event).unwrap_or_else(|_| item.clone());
        if let Some(n) = note {
            if let Ok(i) = self.store().set_review(&item.id, None, Some(&n)) {
                out = i;
            }
        }
        if let Ok(url) = &result {
            self.jira(
                &out,
                cfg,
                Some(&cfg_jira_done(cfg)),
                Some(format!("Merged: {url}")),
            );
        }
        self.publish(&out);
        out
    }

    /// Comments on the PR and the Jira issue for changes and rejects, and
    /// closes the PR on a final reject.
    fn tell_review(
        &self,
        item: &Item,
        cfg: &FactoryConfig,
        kind: DecisionKind,
        note: Option<&str>,
        requeue: bool,
    ) {
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        let text = match (kind, note) {
            (DecisionKind::Changes, Some(n)) => {
                format!("Changes requested in AgentScope: {n}\n\nThe factory will run another try.")
            }
            (DecisionKind::Reject, Some(n)) => format!("Rejected in AgentScope: {n}"),
            (DecisionKind::Reject, None) => "Rejected in AgentScope.".into(),
            _ => return,
        };
        let pr = item.review_url.as_deref().and_then(review::pr_number);
        let host = crate::host::detect(Path::new(&item.repo), &cfg.code_host).ok();
        let token = host
            .as_ref()
            .and_then(|h| self.source_logins().token_for(h));
        if let (Some(n), Some(host), Some(token)) = (pr, host, token) {
            let http = self.http();
            if let Err(e) = review::comment_request(http.as_ref(), &host, &token, n, &text) {
                tracing::warn!("could not comment on the {}: {e}", host.request_word());
            }
            if kind == DecisionKind::Reject && !requeue {
                if let Err(e) = review::close_request(http.as_ref(), &host, &token, n) {
                    tracing::warn!("could not close the {}: {e}", host.request_word());
                }
            }
        }
        self.jira(item, cfg, None, Some(text));
    }

    /// Moves the item's Jira issue to `status` and adds `comment`, when the
    /// item came from Jira and a login exists. Never fails the caller.
    fn jira(
        &self,
        item: &Item,
        cfg: &FactoryConfig,
        status: Option<&str>,
        comment: Option<String>,
    ) {
        if item.source != SourceKind::Jira {
            return;
        }
        let Some(src) = cfg.queue.sources.iter().find_map(|s| match s {
            Source::Jira(j) => Some(j),
            _ => None,
        }) else {
            return;
        };
        let logins = self.source_logins();
        let Some(login) = logins.jira_for(&src.site) else {
            return;
        };
        let http = self.http();
        if let Some(to) = status {
            match review::jira_transition(http.as_ref(), login, src, &item.source_ref, to) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!(key = %item.source_ref, "Jira has no transition to {to}")
                }
                Err(e) => tracing::warn!(key = %item.source_ref, "Jira transition failed: {e}"),
            }
        }
        if let (true, Some(text)) = (src.comment, comment) {
            if let Err(e) = review::jira_comment(http.as_ref(), login, src, &item.source_ref, &text)
            {
                tracing::warn!(key = %item.source_ref, "Jira comment failed: {e}");
            }
        }
    }

    /// Sends a `needs_you` item back to the queue.
    pub fn requeue(&self, id: &ItemId) -> Result<Item, FactoryError> {
        self.apply(id, ItemEvent::Requeue)
    }

    pub fn close(&self, id: &ItemId, reason: String) -> Result<Item, FactoryError> {
        self.apply(id, ItemEvent::Close { reason })
    }

    /// Claims `id` (or the next queued item of `repo`) and runs its loop on
    /// a new thread. Returns the claimed item at once.
    pub fn start(
        self: &Arc<Self>,
        id: Option<&ItemId>,
        repo: Option<&Path>,
    ) -> Result<Item, FactoryError> {
        let (item, cfg) = self.claim(id, repo, "desktop")?;
        let me = Arc::clone(self);
        let id = item.id.clone();
        std::thread::Builder::new()
            .name(format!("factory-loop-{id}"))
            .spawn(move || {
                if let Err(e) = me.run_claimed(&id, &cfg, "desktop", |_| {}) {
                    tracing::error!(item = %id, error = %e, "factory loop failed");
                }
            })
            .map_err(|e| FactoryError::BadRequest(format!("could not start a loop: {e}")))?;
        Ok(item)
    }

    /// Claims and runs one loop on this thread, for `agentscope factory run
    /// --headless`. `on` sees every step.
    pub fn run_blocking(
        &self,
        id: Option<&ItemId>,
        repo: Option<&Path>,
        mut on: impl FnMut(&Progress),
    ) -> Result<Item, FactoryError> {
        let (item, cfg) = self.claim(id, repo, "cli")?;
        on(&Progress::Item { item: item.clone() });
        self.run_claimed(&item.id, &cfg, "cli", on)
    }

    fn claim(
        &self,
        id: Option<&ItemId>,
        repo: Option<&Path>,
        by: &str,
    ) -> Result<(Item, FactoryConfig), FactoryError> {
        if self.paused.load(Ordering::SeqCst) {
            return Err(FactoryError::Paused);
        }
        let repo = match (id, repo) {
            (Some(id), _) => self.store().get(id)?.repo,
            (None, Some(r)) => repo_key(r)?,
            (None, None) => {
                return Err(FactoryError::BadRequest(
                    "name an item or a repo to run".into(),
                ))
            }
        };
        let cfg = load_config(Path::new(&repo))?;
        let mut store = self.store();
        let running = store.running_count(&repo)?;
        if running >= cfg.loops.max_parallel {
            return Err(FactoryError::Busy {
                running,
                max: cfg.loops.max_parallel,
            });
        }
        let item = match id {
            Some(id) => {
                store.apply(id, &ItemEvent::Claim { by: by.into() }, cfg.loops.max_tries)?
            }
            None => store
                .claim_next(&repo, by, cfg.loops.max_tries)?
                .ok_or(FactoryError::QueueEmpty)?,
        };
        drop(store);
        self.publish(&item);
        Ok((item, cfg))
    }

    fn run_claimed(
        &self,
        id: &ItemId,
        cfg: &FactoryConfig,
        loop_name: &str,
        mut on: impl FnMut(&Progress),
    ) -> Result<Item, FactoryError> {
        let repo = PathBuf::from(self.store().get(id)?.repo);
        let stop = Arc::new(AtomicBool::new(false));
        self.stops
            .lock()
            .expect("stops lock")
            .insert(id.clone(), stop.clone());
        self.live.lock().expect("live lock").insert(
            id.clone(),
            LiveLoop {
                started_at: Utc::now(),
                activity: Vec::new(),
                tries: Vec::new(),
                spent_usd: 0.0,
                running: true,
            },
        );
        if let Ok(item) = self.store().get(id) {
            self.jira(&item, cfg, Some(&cfg_jira_in_progress(cfg)), None);
        }
        let runner = Runner {
            store: &self.store,
            cfg,
            repo_root: &repo,
            worktrees_dir: &self.worktrees_dir,
            loop_name,
            cancel: Some(&stop),
        };
        let result = runner.run(id, |p| {
            self.record(&p);
            on(&p);
            let _ = self.tx.send(p);
        });
        self.stops.lock().expect("stops lock").remove(id);
        if let Some(live) = self.live.lock().expect("live lock").get_mut(id) {
            live.running = false;
        }
        let result = result?;
        // A passing loop gets its pull request before the person looks.
        if result.state == ItemState::InReview {
            return self.open_review(id);
        }
        // One last item event so watchers see the loop has let go.
        if let Ok(item) = self.store().get(id) {
            self.publish(&item);
        }
        Ok(result)
    }

    fn record(&self, p: &Progress) {
        let mut live = self.live.lock().expect("live lock");
        match p {
            Progress::Loop { item_id, event } => {
                if let Some(l) = live.get_mut(item_id) {
                    if let LoopEvent::Usage { .. } = event {
                        return;
                    }
                    l.activity.push(event.clone());
                    let extra = l.activity.len().saturating_sub(ACTIVITY_KEPT);
                    l.activity.drain(..extra);
                }
            }
            Progress::Try {
                item_id,
                number,
                report,
            } => {
                if let Some(l) = live.get_mut(item_id) {
                    l.spent_usd += report.cost_usd;
                    l.tries.push(TryRecord {
                        number: *number,
                        report: report.clone(),
                    });
                }
            }
            Progress::Item { .. } => {}
        }
    }
}
