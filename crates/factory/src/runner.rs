//! Drives one item through a loop: claim, worktree, tries, and on to review
//! or `needs_you` (docs/FACTORY.md sections 3 and 5). Blocking; run it on its
//! own thread.
//!
//! Opening the PR or MR and the agent reviewer come in Phase 2: a passing
//! item is committed on its branch and waits in `in_review`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::attempt::{attempt, build_prompt, TryInput, TryReport};
use crate::item::{Item, ItemId, SourceKind};
use crate::lessons;
use crate::lifecycle::{ItemEvent, ItemState};
use crate::store::{FactoryStore, StoreError};
use crate::stream::LoopEvent;
use crate::worktree::{branch_name, Worktree};
use crate::FactoryConfig;

/// Set in the harness's environment so `agentscope mcp` knows its item.
pub const ITEM_ENV: &str = "AGENTSCOPE_FACTORY_ITEM";
/// The repo root the loop works for, also for `agentscope mcp`.
pub const REPO_ENV: &str = "AGENTSCOPE_FACTORY_REPO";

/// What a running loop reports, in order.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Progress {
    /// The item changed state.
    Item { item: Item },
    /// Something the harness did.
    Loop { item_id: ItemId, event: LoopEvent },
    /// A try ended.
    Try {
        item_id: ItemId,
        number: u32,
        report: TryReport,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("item {id} is {state}; only queued or claimed items can run")]
    NotRunnable { id: String, state: &'static str },
}

/// The branch an item's loop works on: `factory/APP-12-fix-dates`.
pub fn item_branch(cfg: &FactoryConfig, item: &Item) -> String {
    let key = match item.source {
        SourceKind::App => item.id.as_str()[item.id.as_str().len() - 6..].to_string(),
        _ => item.source_ref.replace(['/', '#'], "-"),
    };
    branch_name(&cfg.code_host.branch_prefix, &key, &item.title)
}

pub struct Runner<'a> {
    pub store: &'a Mutex<FactoryStore>,
    pub cfg: &'a FactoryConfig,
    pub repo_root: &'a Path,
    /// Worktrees go in `<worktrees_dir>/<item id>`.
    pub worktrees_dir: &'a Path,
    /// Name of this loop, stored as `claimed_by`.
    pub loop_name: &'a str,
    /// Set to stop the loop; the item then needs you.
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
}

impl Runner<'_> {
    fn apply(&self, id: &ItemId, ev: ItemEvent) -> Result<Item, StoreError> {
        self.store
            .lock()
            .expect("factory store lock")
            .apply(id, &ev, self.cfg.loops.max_tries)
    }

    pub fn worktree_path(&self, id: &ItemId) -> PathBuf {
        self.worktrees_dir.join(id.as_str())
    }

    /// Runs `id` until it reaches review or needs a person. Returns the item
    /// as it ends.
    pub fn run(&self, id: &ItemId, mut on: impl FnMut(Progress)) -> Result<Item, RunnerError> {
        let emit = |item: Item, on: &mut dyn FnMut(Progress)| {
            on(Progress::Item { item: item.clone() });
            item
        };
        let item = self.store.lock().expect("factory store lock").get(id)?;
        let item = match item.state {
            ItemState::Queued => emit(
                self.apply(
                    id,
                    ItemEvent::Claim {
                        by: self.loop_name.into(),
                    },
                )?,
                &mut on,
            ),
            ItemState::Claimed => item,
            s => {
                return Err(RunnerError::NotRunnable {
                    id: id.0.clone(),
                    state: s.as_str(),
                })
            }
        };
        emit(self.apply(id, ItemEvent::BuildContext)?, &mut on);

        let branch = item_branch(self.cfg, &item);
        let wt = match Worktree::open(
            self.repo_root,
            &self.worktree_path(id),
            &branch,
            &self.cfg.code_host.base_branch,
        ) {
            Ok(wt) => wt,
            Err(e) => {
                let reason = format!("could not create the worktree: {e}");
                return Ok(emit(
                    self.apply(id, ItemEvent::LimitHit { reason })?,
                    &mut on,
                ));
            }
        };

        let lessons: Vec<String> = lessons::load(
            self.repo_root,
            self.cfg,
            self.cfg.brain.lessons_per_loop as usize,
        )
        .into_iter()
        .map(|l| l.text)
        .collect();
        let mut notes = self.earlier_notes(id)?;
        let env = vec![
            (ITEM_ENV.to_string(), id.0.clone()),
            (
                REPO_ENV.to_string(),
                self.repo_root.to_string_lossy().into_owned(),
            ),
        ];
        let limit = Duration::from_secs(u64::from(self.cfg.loops.time_limit_minutes) * 60);
        let budget = self.cfg.loops.budget_usd_per_item;
        let mut spent = 0.0;
        let mut item = emit(self.apply(id, ItemEvent::StartAct)?, &mut on);

        loop {
            let number = item.tries;
            let prompt = build_prompt(&item, &lessons, &notes, self.cfg);
            let report = attempt(
                TryInput {
                    cfg: self.cfg,
                    harness: self.cfg.loops.harness,
                    worktree: &wt.path,
                    prompt: &prompt,
                    env: env.clone(),
                    limit,
                    cancel: self.cancel,
                },
                || wt.changed_files(),
                |ev| {
                    on(Progress::Loop {
                        item_id: id.clone(),
                        event: ev.clone(),
                    })
                },
            );
            let report = match report {
                Ok(r) => r,
                Err(e) => {
                    let reason = format!("try {number} could not run: {e}");
                    return Ok(emit(
                        self.apply(id, ItemEvent::LimitHit { reason })?,
                        &mut on,
                    ));
                }
            };
            spent += report.cost_usd;
            on(Progress::Try {
                item_id: id.clone(),
                number,
                report: report.clone(),
            });
            emit(self.apply(id, ItemEvent::ActDone)?, &mut on);

            if report.passed {
                let msg = format!(
                    "{}\n\nFactory item {} ({})",
                    item.title, id, item.source_ref
                );
                if let Err(e) = wt.commit_all(&msg) {
                    let reason = format!("could not commit the change: {e}");
                    return Ok(emit(
                        self.apply(id, ItemEvent::VerifyFailed { reason })?,
                        &mut on,
                    ));
                }
                return Ok(emit(
                    self.apply(id, ItemEvent::VerifyPassed { review_url: None })?,
                    &mut on,
                ));
            }

            let reason = report.reason.unwrap_or_else(|| "the try failed".into());
            if report.timed_out || report.cancelled {
                return Ok(emit(
                    self.apply(id, ItemEvent::LimitHit { reason })?,
                    &mut on,
                ));
            }
            item = emit(
                self.apply(
                    id,
                    ItemEvent::VerifyFailed {
                        reason: reason.clone(),
                    },
                )?,
                &mut on,
            );
            if item.state != ItemState::Acting {
                return Ok(item);
            }
            if budget > 0.0 && spent >= budget {
                let reason = format!("spent ${spent:.2} of the ${budget:.2} item budget");
                return Ok(emit(
                    self.apply(id, ItemEvent::LimitHit { reason })?,
                    &mut on,
                ));
            }
            notes.push(format!("Try {number} failed: {reason}"));
        }
    }

    /// Why earlier runs of this item failed or were sent back, so a requeued
    /// item does not repeat them.
    fn earlier_notes(&self, id: &ItemId) -> Result<Vec<String>, StoreError> {
        let events = self.store.lock().expect("factory store lock").events(id)?;
        Ok(events
            .into_iter()
            .filter_map(|e| match e.event {
                ItemEvent::VerifyFailed { reason } | ItemEvent::SendBack { reason } => {
                    Some(format!("An earlier try failed: {reason}"))
                }
                ItemEvent::LimitHit { reason } => Some(format!("An earlier run stopped: {reason}")),
                ItemEvent::RequestChanges { note, by } => {
                    Some(format!("{by} asked for changes: {note}"))
                }
                ItemEvent::Reject {
                    note: Some(note),
                    by,
                    ..
                } => Some(format!("{by} rejected an earlier change: {note}")),
                _ => None,
            })
            .collect())
    }
}
