//! The factory as one object the local API, the CLI and the desktop app
//! share (docs/FACTORY.md section 10).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::item::{priority_of, Item, ItemId, ItemKind, NewItem, SourceKind};
use crate::lessons::{self, Lesson};
use crate::lifecycle::{ItemEvent, ItemState};
use crate::runner::{Progress, Runner, RunnerError};
use crate::store::{FactoryStore, StoreError, StoredEvent};
use crate::{ConfigError, FactoryConfig, CONFIG_PATH};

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
    #[error("{0}")]
    BadRequest(String),
}

/// What `agentscope factory add` and `POST /v1/factory/items` take.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approve,
    Changes,
    Reject,
}

/// A person's answer at the review gate (`POST /v1/factory/decision`).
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub paused: bool,
    /// Item count per state, over every repo.
    pub counts: BTreeMap<ItemState, u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemDetail {
    pub item: Item,
    pub history: Vec<StoredEvent>,
    /// Where the loop works, once it has started.
    pub worktree: Option<String>,
}

pub struct Factory {
    store: Mutex<FactoryStore>,
    worktrees_dir: PathBuf,
    paused: AtomicBool,
    tx: broadcast::Sender<Progress>,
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
        Ok(ItemDetail {
            item,
            history,
            worktree: wt.exists().then(|| wt.display().to_string()),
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
                note,
                by,
                requeue: req.requeue,
            },
        };
        self.apply(&req.item, ev)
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
        let runner = Runner {
            store: &self.store,
            cfg,
            repo_root: &repo,
            worktrees_dir: &self.worktrees_dir,
            loop_name,
        };
        Ok(runner.run(id, |p| {
            on(&p);
            let _ = self.tx.send(p);
        })?)
    }
}
