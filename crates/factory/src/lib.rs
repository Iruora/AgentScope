//! The AgentScope software factory engine. See `docs/FACTORY.md`.
//!
//! This crate holds what every runner shares (desktop app, CLI, cloud
//! runner): the `factory.yml` model, the item lifecycle and the item store.
//! It has no Tauri or harness dependencies.

pub mod attempt;
pub mod config;
pub mod harness;
pub mod item;
pub mod lifecycle;
pub mod proc;
pub mod run;
pub mod store;
pub mod stream;
pub mod verify;
pub mod walls;
pub mod worktree;

pub use config::{ConfigError, FactoryConfig};
pub use item::{Item, ItemId, ItemKind, NewItem, SourceKind};
pub use lifecycle::{ItemEvent, ItemState, TransitionError};
pub use store::{FactoryStore, StoreError, StoredEvent};

/// Where a repo keeps its factory file, relative to the repo root.
pub const CONFIG_PATH: &str = ".agentscope/factory.yml";
