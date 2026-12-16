//! A unit of work in the queue, whatever its source.

use serde::{Deserialize, Serialize};

use crate::lifecycle::ItemState;

/// Sortable id: milliseconds since the epoch in hex, then 8 random hex digits.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ItemId(pub String);

impl ItemId {
    pub fn new() -> Self {
        let ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut r = [0u8; 4];
        getrandom::fill(&mut r).expect("os random");
        ItemId(format!("{ms:012x}{:08x}", u32::from_be_bytes(r)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ItemId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    App,
    Github,
    Gitlab,
    Jira,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::App => "app",
            SourceKind::Github => "github",
            SourceKind::Gitlab => "gitlab",
            SourceKind::Jira => "jira",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "app" => SourceKind::App,
            "github" => SourceKind::Github,
            "gitlab" => SourceKind::Gitlab,
            "jira" => SourceKind::Jira,
            _ => return None,
        })
    }
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    Bug,
    Feature,
    Ask,
    Task,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Bug => "bug",
            ItemKind::Feature => "feature",
            ItemKind::Ask => "ask",
            ItemKind::Task => "task",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "bug" => ItemKind::Bug,
            "feature" => ItemKind::Feature,
            "ask" => ItemKind::Ask,
            "task" => ItemKind::Task,
            _ => return None,
        })
    }

    /// Jira issue type name to kind (docs/FACTORY.md 4.3).
    pub fn from_jira_type(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "bug" => ItemKind::Bug,
            "story" => ItemKind::Feature,
            "task" | "sub-task" | "subtask" => ItemKind::Task,
            _ => ItemKind::Ask,
        }
    }
}

/// What a source hands the store. The store assigns id, state and times.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewItem {
    pub source: SourceKind,
    /// The item's id at its source (`APP-123`, `owner/repo#12`). Unique per
    /// source, so polling the same issue twice keeps one item. Empty for app
    /// items, which get their own id.
    pub source_ref: String,
    pub title: String,
    pub kind: ItemKind,
    pub body: String,
    pub acceptance: Vec<String>,
    pub labels: Vec<String>,
    pub link: Option<String>,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub repo: String,
    pub source: SourceKind,
    pub source_ref: String,
    pub title: String,
    pub kind: ItemKind,
    /// Lower runs first (index in `queue.priority_labels`).
    pub priority: u32,
    pub body: String,
    pub acceptance: Vec<String>,
    pub labels: Vec<String>,
    pub link: Option<String>,
    pub state: ItemState,
    /// Tries started so far, 0 before the first act.
    pub tries: u32,
    /// The loop holding the item while it runs.
    pub claimed_by: Option<String>,
    /// The pull or merge request, once the engine opened one.
    #[serde(default)]
    pub review_url: Option<String>,
    /// Why the PR could not be opened or merged, for the person.
    #[serde(default)]
    pub review_note: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Index of the first of `labels` in `priority_labels` (case-insensitive),
/// or `priority_labels.len()` when none match.
pub fn priority_of(labels: &[String], priority_labels: &[String]) -> u32 {
    priority_labels
        .iter()
        .position(|p| labels.iter().any(|l| l.eq_ignore_ascii_case(p)))
        .unwrap_or(priority_labels.len()) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_sort_by_time_and_differ() {
        let a = ItemId::new();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = ItemId::new();
        assert!(a < b);
        assert_eq!(a.as_str().len(), 20);
        assert_ne!(ItemId::new(), ItemId::new());
    }

    #[test]
    fn priority_follows_label_order() {
        let order: Vec<String> = ["urgent", "high", "low"].map(String::from).to_vec();
        assert_eq!(priority_of(&["Low".into(), "HIGH".into()], &order), 1);
        assert_eq!(priority_of(&["docs".into()], &order), 3);
        assert_eq!(priority_of(&[], &order), 3);
    }

    #[test]
    fn jira_types_map_to_kinds() {
        assert_eq!(ItemKind::from_jira_type("Bug"), ItemKind::Bug);
        assert_eq!(ItemKind::from_jira_type("Story"), ItemKind::Feature);
        assert_eq!(ItemKind::from_jira_type("Sub-task"), ItemKind::Task);
        assert_eq!(ItemKind::from_jira_type("Epic"), ItemKind::Ask);
    }
}
