//! The AgentScope software factory engine. See `docs/FACTORY.md`.
//!
//! This crate holds what every runner shares (desktop app, CLI, cloud
//! runner): the `factory.yml` model, the item lifecycle and store, the loop
//! runner, and the local API. It has no Tauri dependencies.

pub mod api;
pub mod attempt;
pub mod config;
pub mod harness;
pub mod host;
pub mod item;
pub mod lessons;
pub mod lifecycle;
pub mod path_env;
pub mod proc;
pub mod review;
pub mod run;
pub mod runner;
pub mod service;
pub mod sources;
pub mod store;
pub mod stream;
pub mod verify;
pub mod walls;
pub mod worktree;

pub use config::{ConfigError, FactoryConfig};
pub use item::{Item, ItemId, ItemKind, NewItem, SourceKind};
pub use lifecycle::{ItemEvent, ItemState, TransitionError};
pub use service::{Factory, FactoryError};
pub use store::{FactoryStore, StoreError, StoredEvent};

/// Where a repo keeps its factory file, relative to the repo root.
pub const CONFIG_PATH: &str = ".agentscope/factory.yml";

/// The starter `factory.yml`: the Careful factory, with every key explained.
pub const STARTER_CONFIG: &str = include_str!("../../../docs/factory/default.yml");
