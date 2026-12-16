//! Items and their history in SQLite (`<data dir>/factory.sqlite`).
//!
//! The factory keeps its own database, apart from the monitor's store, so the
//! two can change schema independently. Every state change goes through
//! [`FactoryStore::apply`], which runs [`crate::lifecycle::next`] and writes
//! the change and its event in one transaction.

use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;
use thiserror::Error;

use crate::item::{Item, ItemId, ItemKind, NewItem, SourceKind};
use crate::lifecycle::{self, ItemEvent, ItemState, TransitionError};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Transition(#[from] TransitionError),
    #[error("no item {0}")]
    NotFound(String),
    #[error("bad value in the factory store: {0}")]
    Corrupt(String),
}

const MIGRATIONS: &[&str] = &[
    r#"
    CREATE TABLE factory_item (
        id          TEXT PRIMARY KEY,
        repo        TEXT NOT NULL,
        source      TEXT NOT NULL,
        source_ref  TEXT NOT NULL,
        title       TEXT NOT NULL,
        kind        TEXT NOT NULL,
        priority    INTEGER NOT NULL,
        body        TEXT NOT NULL,
        acceptance  TEXT NOT NULL,
        labels      TEXT NOT NULL,
        link        TEXT,
        state       TEXT NOT NULL,
        tries       INTEGER NOT NULL DEFAULT 0,
        claimed_by  TEXT,
        created_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL,
        UNIQUE (repo, source, source_ref)
    );
    CREATE INDEX factory_item_queue ON factory_item (repo, state, priority, created_at);
    CREATE TABLE factory_event (
        seq         INTEGER PRIMARY KEY AUTOINCREMENT,
        item_id     TEXT NOT NULL REFERENCES factory_item(id) ON DELETE CASCADE,
        at          TEXT NOT NULL,
        event       TEXT NOT NULL,
        from_state  TEXT NOT NULL,
        to_state    TEXT NOT NULL,
        tries       INTEGER NOT NULL,
        detail      TEXT NOT NULL
    );
    CREATE INDEX factory_event_item ON factory_event (item_id, seq);
"#,
    r#"
    ALTER TABLE factory_item ADD COLUMN review_url TEXT;
    ALTER TABLE factory_item ADD COLUMN review_note TEXT;
"#,
];

/// One recorded change of an item.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredEvent {
    #[cfg_attr(feature = "specta", specta(type = f64))]
    pub seq: i64,
    pub item_id: ItemId,
    pub at: DateTime<Utc>,
    pub from: ItemState,
    pub to: ItemState,
    pub tries: u32,
    pub event: ItemEvent,
}

pub struct FactoryStore {
    conn: Connection,
}

impl FactoryStore {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version.max(0) as usize) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(FactoryStore { conn })
    }

    /// Adds an item to `repo`'s queue, or returns the one already there for
    /// the same source and `source_ref` (polling a source twice is harmless).
    pub fn add(&mut self, repo: &str, new: NewItem, priority: u32) -> Result<Item, StoreError> {
        let id = ItemId::new();
        let source_ref = if new.source_ref.is_empty() {
            id.0.clone()
        } else {
            new.source_ref.clone()
        };
        let now = Utc::now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM factory_item WHERE repo = ?1 AND source = ?2 AND source_ref = ?3",
                params![repo, new.source.as_str(), source_ref],
                |r| r.get(0),
            )
            .optional()?;
        let id = match existing {
            Some(existing) => ItemId(existing),
            None => {
                tx.execute(
                    "INSERT INTO factory_item (id, repo, source, source_ref, title, kind, priority, body, acceptance,
                     labels, link, state, tries, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'queued', 0, ?12, ?12)",
                    params![
                        id.0,
                        repo,
                        new.source.as_str(),
                        source_ref,
                        new.title,
                        new.kind.as_str(),
                        priority,
                        new.body,
                        json(&new.acceptance),
                        json(&new.labels),
                        new.link,
                        now.to_rfc3339(),
                    ],
                )?;
                id
            }
        };
        tx.commit()?;
        self.get(&id)
    }

    /// Adds an item from a polled source, or refreshes the copy already
    /// here while it is still queued (the issue may have been edited). An
    /// item that is running or done keeps what it started with.
    pub fn upsert(
        &mut self,
        repo: &str,
        new: NewItem,
        priority: u32,
    ) -> Result<(Item, bool), StoreError> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM factory_item WHERE repo = ?1 AND source = ?2 AND source_ref = ?3",
                params![repo, new.source.as_str(), new.source_ref],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = existing else {
            return Ok((self.add(repo, new, priority)?, true));
        };
        self.conn.execute(
            "UPDATE factory_item SET title = ?2, kind = ?3, priority = ?4, body = ?5, acceptance = ?6,
             labels = ?7, link = ?8
             WHERE id = ?1 AND state = 'queued'
               AND (title, kind, priority, body, acceptance, labels, IFNULL(link, ''))
                   IS NOT (?2, ?3, ?4, ?5, ?6, ?7, IFNULL(?8, ''))",
            params![
                id,
                new.title,
                new.kind.as_str(),
                priority,
                new.body,
                json(&new.acceptance),
                json(&new.labels),
                new.link,
            ],
        )?;
        Ok((self.get(&ItemId(id))?, false))
    }

    pub fn get(&self, id: &ItemId) -> Result<Item, StoreError> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM factory_item WHERE id = ?1"),
                [&id.0],
                row_to_item,
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))?
    }

    /// Items of `repo`, in queue order (priority, then oldest first),
    /// optionally only those in `states`.
    pub fn list(&self, repo: &str, states: &[ItemState]) -> Result<Vec<Item>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM factory_item WHERE repo = ?1 ORDER BY priority, created_at, id"
        ))?;
        let rows = stmt.query_map([repo], row_to_item)?;
        let mut out = Vec::new();
        for r in rows {
            let item = r??;
            if states.is_empty() || states.contains(&item.state) {
                out.push(item);
            }
        }
        Ok(out)
    }

    /// Items of every repo, newest change first, optionally only those in
    /// `states`.
    pub fn list_all(&self, states: &[ItemState]) -> Result<Vec<Item>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM factory_item ORDER BY updated_at DESC, id"
        ))?;
        let rows = stmt.query_map([], row_to_item)?;
        let mut out = Vec::new();
        for r in rows {
            let item = r??;
            if states.is_empty() || states.contains(&item.state) {
                out.push(item);
            }
        }
        Ok(out)
    }

    /// How many of `repo`'s items a loop holds right now.
    pub fn running_count(&self, repo: &str) -> Result<u32, StoreError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM factory_item WHERE repo = ?1 AND state IN ('claimed','context','acting','verifying')",
            [repo],
            |r| r.get(0),
        )?)
    }

    /// Takes the next queued item of `repo` for loop `by`, if any. Safe when
    /// several loops or processes ask at once: only one of them gets an item.
    pub fn claim_next(
        &mut self,
        repo: &str,
        by: &str,
        max_tries: u32,
    ) -> Result<Option<Item>, StoreError> {
        // Another process may claim the item between the read and the write;
        // then `apply` refuses (it is no longer queued) and we try the next.
        for _ in 0..8 {
            let id: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM factory_item WHERE repo = ?1 AND state = 'queued'
                     ORDER BY priority, created_at, id LIMIT 1",
                    [repo],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = id else { return Ok(None) };
            match self.apply(&ItemId(id), &ItemEvent::Claim { by: by.into() }, max_tries) {
                Ok(item) => return Ok(Some(item)),
                Err(StoreError::Transition(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    /// Moves an item by `event` and records it. Fails, changing nothing, when
    /// the event does not fit the item's current state.
    pub fn apply(
        &mut self,
        id: &ItemId,
        event: &ItemEvent,
        max_tries: u32,
    ) -> Result<Item, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cur = tx
            .query_row(
                &format!("SELECT {COLS} FROM factory_item WHERE id = ?1"),
                [&id.0],
                row_to_item,
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(id.0.clone()))??;
        let (to, tries) = lifecycle::next(cur.state, cur.tries, max_tries, event)?;
        let claimed_by = match event {
            ItemEvent::Claim { by } => Some(by.clone()),
            _ if to.is_running() || to == ItemState::InReview || to == ItemState::Merging => {
                cur.claimed_by.clone()
            }
            _ => None,
        };
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE factory_item SET state = ?2, tries = ?3, claimed_by = ?4, updated_at = ?5 WHERE id = ?1",
            params![id.0, to.as_str(), tries, claimed_by, now],
        )?;
        tx.execute(
            "INSERT INTO factory_event (item_id, at, event, from_state, to_state, tries, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id.0,
                now,
                event.name(),
                cur.state.as_str(),
                to.as_str(),
                tries,
                json(event)
            ],
        )?;
        tx.commit()?;
        self.get(id)
    }

    /// Records the item's pull request (or why none could be opened or
    /// merged). `url: None` keeps the URL already stored.
    pub fn set_review(
        &mut self,
        id: &ItemId,
        url: Option<&str>,
        note: Option<&str>,
    ) -> Result<Item, StoreError> {
        let n = self.conn.execute(
            "UPDATE factory_item SET review_url = COALESCE(?2, review_url), review_note = ?3, updated_at = ?4 WHERE id = ?1",
            params![id.0, url, note, Utc::now().to_rfc3339()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id.0.clone()));
        }
        self.get(id)
    }

    /// An item's history, oldest first.
    pub fn events(&self, id: &ItemId) -> Result<Vec<StoredEvent>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, item_id, at, from_state, to_state, tries, detail FROM factory_event
             WHERE item_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([&id.0], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (seq, item_id, at, from, to, tries, detail) = r?;
            out.push(StoredEvent {
                seq,
                item_id: ItemId(item_id),
                at: time(&at)?,
                from: state(&from)?,
                to: state(&to)?,
                tries,
                event: serde_json::from_str(&detail)
                    .map_err(|e| StoreError::Corrupt(e.to_string()))?,
            });
        }
        Ok(out)
    }
}

const COLS: &str = "id, repo, source, source_ref, title, kind, priority, body, acceptance, labels, link, state, tries,
    claimed_by, created_at, updated_at, review_url, review_note";

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("serializable")
}

fn state(s: &str) -> Result<ItemState, StoreError> {
    ItemState::parse(s).ok_or_else(|| StoreError::Corrupt(format!("state {s}")))
}

fn time(s: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| StoreError::Corrupt(format!("time {s}: {e}")))
}

fn list(s: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(s).map_err(|e| StoreError::Corrupt(e.to_string()))
}

/// The outer `Result` is rusqlite's; the inner one reports values this
/// version cannot read.
fn row_to_item(r: &Row<'_>) -> rusqlite::Result<Result<Item, StoreError>> {
    let source: String = r.get(2)?;
    let kind: String = r.get(5)?;
    let st: String = r.get(11)?;
    let acceptance: String = r.get(8)?;
    let labels: String = r.get(9)?;
    let created: String = r.get(14)?;
    let updated: String = r.get(15)?;
    let (review_url, review_note) = (r.get(16)?, r.get(17)?);
    let (id, repo, source_ref, title, priority, body, link, tries, claimed_by) = (
        r.get(0)?,
        r.get(1)?,
        r.get(3)?,
        r.get(4)?,
        r.get(6)?,
        r.get(7)?,
        r.get(10)?,
        r.get(12)?,
        r.get(13)?,
    );
    Ok((|| {
        Ok(Item {
            id: ItemId(id),
            repo,
            source: SourceKind::parse(&source)
                .ok_or_else(|| StoreError::Corrupt(format!("source {source}")))?,
            source_ref,
            title,
            kind: ItemKind::parse(&kind)
                .ok_or_else(|| StoreError::Corrupt(format!("kind {kind}")))?,
            priority,
            body,
            acceptance: list(&acceptance)?,
            labels: list(&labels)?,
            link,
            state: state(&st)?,
            tries,
            claimed_by,
            review_url,
            review_note,
            created_at: time(&created)?,
            updated_at: time(&updated)?,
        })
    })())
}
