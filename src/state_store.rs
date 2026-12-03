use crate::config::AppDirs;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HiddenEntry {
    pub workshop_id: u64,
    pub title: String,
    pub kind: ChangeKind,
    pub hidden_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HiddenStore {
    pub entries: BTreeMap<u64, HiddenEntry>,
}

impl HiddenStore {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.hidden_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading hidden store {}", path.display()))?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.hidden_file();
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)
            .with_context(|| format!("failed writing hidden store {}", path.display()))?;
        Ok(())
    }

    pub fn is_hidden(&self, workshop_id: u64) -> bool {
        self.entries.contains_key(&workshop_id)
    }

    #[cfg(test)]
    pub fn hide(&mut self, workshop_id: u64, title: String, kind: ChangeKind) {
        self.entries.insert(
            workshop_id,
            HiddenEntry {
                workshop_id,
                title,
                kind,
                hidden_at: Utc::now(),
            },
        );
    }

    pub fn unhide(&mut self, workshop_id: u64) -> Option<HiddenEntry> {
        self.entries.remove(&workshop_id)
    }

    /// Puts back an entry exactly as it was, keeping its original `hidden_at` (used by undo).
    pub fn restore(&mut self, entry: HiddenEntry) {
        self.entries.insert(entry.workshop_id, entry);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Apply,
    Rollback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItem {
    pub workshop_id: u64,
    pub package_id: Option<String>,
    pub title: String,
    pub action: ChangeKind,
    #[serde(default)]
    pub rolled_back: bool,
    #[serde(default)]
    pub rolled_back_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateBlock {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub kind: BlockKind,
    #[serde(default)]
    pub source_block_id: Option<String>,
    pub items: Vec<HistoryItem>,
}

impl UpdateBlock {
    pub fn pending_rollback_count(&self) -> usize {
        self.items.iter().filter(|i| !i.rolled_back).count()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryStore {
    pub blocks: Vec<UpdateBlock>,
}

impl HistoryStore {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.history_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading history store {}", path.display()))?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.history_file();
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)
            .with_context(|| format!("failed writing history store {}", path.display()))?;
        Ok(())
    }

    pub fn record_apply(&mut self, items: Vec<HistoryItem>) -> Option<String> {
        if items.is_empty() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        self.blocks.insert(
            0,
            UpdateBlock {
                id: id.clone(),
                timestamp: Utc::now(),
                kind: BlockKind::Apply,
                source_block_id: None,
                items,
            },
        );
        Some(id)
    }

    /// Records a rollback block and marks the rolled-back items on their source blocks in place.
    pub fn record_rollback(
        &mut self,
        source_block_ids: &[(String, u64)],
        applied_inverse_items: Vec<HistoryItem>,
    ) -> Option<String> {
        if applied_inverse_items.is_empty() {
            return None;
        }
        let now = Utc::now();
        let applied_ids: std::collections::HashSet<u64> = applied_inverse_items
            .iter()
            .map(|i| i.workshop_id)
            .collect();

        for (block_id, wid) in source_block_ids {
            if !applied_ids.contains(wid) {
                continue;
            }
            if let Some(block) = self.blocks.iter_mut().find(|b| &b.id == block_id) {
                for item in &mut block.items {
                    if item.workshop_id == *wid && !item.rolled_back {
                        item.rolled_back = true;
                        item.rolled_back_at = Some(now);
                    }
                }
            }
        }

        let single_source = {
            let mut uniq: Vec<&str> = source_block_ids.iter().map(|(b, _)| b.as_str()).collect();
            uniq.sort_unstable();
            uniq.dedup();
            if uniq.len() == 1 {
                Some(uniq[0].to_string())
            } else {
                None
            }
        };

        let id = Uuid::new_v4().to_string();
        self.blocks.insert(
            0,
            UpdateBlock {
                id: id.clone(),
                timestamp: now,
                kind: BlockKind::Rollback,
                source_block_id: single_source,
                items: applied_inverse_items,
            },
        );
        Some(id)
    }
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
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataCache {
    pub items: HashMap<u64, WorkshopItemMeta>,
}

impl MetadataCache {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.metadata_cache_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading metadata cache {}", path.display()))?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.metadata_cache_file();
        let json = serde_json::to_string(&self)?;
        fs::write(&path, json)
            .with_context(|| format!("failed writing metadata cache {}", path.display()))?;
        Ok(())
    }

    pub fn thumbnail_path(dirs: &AppDirs, workshop_id: u64) -> PathBuf {
        dirs.thumbnails_dir.join(format!("{workshop_id}.img"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn hidden_store_persists() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        let mut store = HiddenStore::default();
        store.hide(761421485, "Allow Tool".into(), ChangeKind::Remove);
        store.save(&dirs).unwrap();

        let loaded = HiddenStore::load(&dirs).unwrap();
        assert!(loaded.is_hidden(761421485));
        assert_eq!(loaded.entries[&761421485].title, "Allow Tool");
    }

    #[test]
    fn history_marks_rolled_back_items_in_place() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        let mut hist = HistoryStore::default();
        let bid = hist
            .record_apply(vec![
                HistoryItem {
                    workshop_id: 100,
                    package_id: Some("a.one".into()),
                    title: "Mod One".into(),
                    action: ChangeKind::Add,
                    rolled_back: false,
                    rolled_back_at: None,
                },
                HistoryItem {
                    workshop_id: 200,
                    package_id: Some("b.two".into()),
                    title: "Mod Two".into(),
                    action: ChangeKind::Remove,
                    rolled_back: false,
                    rolled_back_at: None,
                },
            ])
            .unwrap();

        hist.record_rollback(
            &[(bid.clone(), 100)],
            vec![HistoryItem {
                workshop_id: 100,
                package_id: Some("a.one".into()),
                title: "Mod One".into(),
                action: ChangeKind::Remove,
                rolled_back: false,
                rolled_back_at: None,
            }],
        );
        hist.save(&dirs).unwrap();

        let loaded = HistoryStore::load(&dirs).unwrap();
        assert_eq!(loaded.blocks.len(), 2);
        assert_eq!(loaded.blocks[0].kind, BlockKind::Rollback);
        assert_eq!(loaded.blocks[1].id, bid);
        assert!(loaded.blocks[1].items[0].rolled_back);
        assert!(!loaded.blocks[1].items[1].rolled_back);
        assert_eq!(loaded.blocks[1].pending_rollback_count(), 1);
    }
}
