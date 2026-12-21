//! Shared mod metadata and change-direction types used across Steam, safety, core, and UI.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopItemMeta {
    pub workshop_id: u64,
    pub title: String,
    pub description: String,
    pub preview_url: Option<String>,
    pub file_size: u64,
    pub time_updated: i64,
    pub time_created: i64,
    pub subscriptions: u64,
    pub tags: Vec<String>,
    pub creator_steam_id: Option<String>,
    #[serde(default)]
    pub creator_name: Option<String>,
    /// Workshop depot manifest GID (`hcontent_file`), used to distinguish real
    /// file updates from description/tag-only edits that bump `time_updated`.
    #[serde(default)]
    pub content_manifest: Option<String>,
    pub fetched_at: DateTime<Utc>,
}

/// Download sizes the Web API reported for `wids`.
pub fn known_sizes(
    meta: &HashMap<u64, Arc<WorkshopItemMeta>>,
    wids: impl IntoIterator<Item = u64>,
) -> HashMap<u64, u64> {
    wids.into_iter()
        .filter_map(|w| meta.get(&w).map(|m| (w, m.file_size)).filter(|(_, s)| *s > 0))
        .collect()
}
