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
    Delete,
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
        let mut store: Self = serde_json::from_str(&raw).unwrap_or_default();
        store.blocks.retain(|b| b.pending_rollback_count() > 0);
        Ok(store)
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
        self.record_block(BlockKind::Apply, items)
    }

    pub fn record_delete(&mut self, items: Vec<HistoryItem>) -> Option<String> {
        self.record_block(BlockKind::Delete, items)
    }

    fn record_block(&mut self, kind: BlockKind, items: Vec<HistoryItem>) -> Option<String> {
        if items.is_empty() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        self.blocks.insert(
            0,
            UpdateBlock {
                id: id.clone(),
                timestamp: Utc::now(),
                kind,
                source_block_id: None,
                items,
            },
        );
        Some(id)
    }

    /// Marks rolled-back items on their source blocks and drops any block that has
    /// been entirely rolled back so finished rollbacks leave the Recent list.
    pub fn record_rollback(
        &mut self,
        source_block_ids: &[(String, u64)],
        applied_inverse_items: Vec<HistoryItem>,
    ) {
        if applied_inverse_items.is_empty() {
            return;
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

        self.blocks.retain(|b| b.pending_rollback_count() > 0);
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
    /// Workshop IDs verified dead/unlisted (`result != 1`) with the check timestamp,
    /// so warm startups skip re-querying dead entries on every launch.
    #[serde(default)]
    pub dead_ids: HashMap<u64, DateTime<Utc>>,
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

    /// Saves the cache atomically via a temporary file so concurrent reads never see partial JSON.
    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.metadata_cache_file();
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string(self)?;
        fs::write(&tmp, json)
            .with_context(|| format!("failed writing temp metadata cache {}", tmp.display()))?;
        fs::rename(&tmp, &path)
            .with_context(|| format!("failed replacing metadata cache {}", path.display()))?;
        Ok(())
    }

    /// Removes metadata, dead-ID markers, and cached thumbnails for Workshop IDs
    /// that are no longer referenced anywhere (not upstream, installed, hidden, or in history).
    /// Returns `(pruned_meta, pruned_thumbs)`.
    pub fn prune_unused(
        &mut self,
        dirs: &AppDirs,
        keep_ids: &std::collections::HashSet<u64>,
        keep_dead_ids: &std::collections::HashSet<u64>,
    ) -> (usize, usize) {
        let before_meta = self.items.len() + self.dead_ids.len();
        self.items.retain(|wid, _| keep_ids.contains(wid));
        let now = Utc::now();
        self.dead_ids.retain(|wid, seen_at| {
            (keep_ids.contains(wid) || keep_dead_ids.contains(wid))
                && (now - *seen_at) < chrono::Duration::days(7)
        });
        let pruned_meta = before_meta.saturating_sub(self.items.len() + self.dead_ids.len());

        let mut pruned_thumbs = 0usize;
        if let Ok(entries) = fs::read_dir(&dirs.thumbnails_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(wid) = stem.parse::<u64>()
                    && !keep_ids.contains(&wid)
                    && fs::remove_file(&path).is_ok()
                {
                    pruned_thumbs += 1;
                }
            }
        }
        (pruned_meta, pruned_thumbs)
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
    fn history_marks_partial_rollback_and_removes_fully_rolled_block() {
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

        // Partial rollback: source block stays with 1 remaining item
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

        let mut loaded = HistoryStore::load(&dirs).unwrap();
        assert_eq!(loaded.blocks.len(), 1);
        assert_eq!(loaded.blocks[0].id, bid);
        assert!(loaded.blocks[0].items[0].rolled_back);
        assert!(!loaded.blocks[0].items[1].rolled_back);
        assert_eq!(loaded.blocks[0].pending_rollback_count(), 1);

        // Rolling back the remaining item removes the entire block from Recent
        loaded.record_rollback(
            &[(bid.clone(), 200)],
            vec![HistoryItem {
                workshop_id: 200,
                package_id: Some("b.two".into()),
                title: "Mod Two".into(),
                action: ChangeKind::Add,
                rolled_back: false,
                rolled_back_at: None,
            }],
        );
        assert!(loaded.blocks.is_empty());
    }

    #[test]
    fn metadata_cache_prunes_unneeded_entries_and_thumbnails() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        dirs.ensure_all().unwrap();

        let mut cache = MetadataCache::default();
        let now = Utc::now();
        for wid in [10u64, 20u64] {
            cache.items.insert(
                wid,
                WorkshopItemMeta {
                    workshop_id: wid,
                    title: format!("Mod {wid}"),
                    description: String::new(),
                    preview_url: None,
                    file_size: 100,
                    time_updated: 1_700_000_000,
                    time_created: 1_700_000_000,
                    subscriptions: 1,
                    tags: vec![],
                    creator_steam_id: None,
                    fetched_at: now,
                },
            );
            fs::write(MetadataCache::thumbnail_path(&dirs, wid), b"img").unwrap();
        }
        cache.dead_ids.insert(30, now);
        cache.dead_ids.insert(40, now);

        let keep: std::collections::HashSet<u64> = [10].into_iter().collect();
        let keep_dead: std::collections::HashSet<u64> = [30].into_iter().collect();
        let (pruned_meta, pruned_thumbs) = cache.prune_unused(&dirs, &keep, &keep_dead);
        assert_eq!(pruned_meta, 2); // item 20 + dead 40
        assert_eq!(pruned_thumbs, 1); // thumb 20
        assert!(cache.items.contains_key(&10) && !cache.items.contains_key(&20));
        assert!(cache.dead_ids.contains_key(&30) && !cache.dead_ids.contains_key(&40));
        assert!(MetadataCache::thumbnail_path(&dirs, 10).is_file());
        assert!(!MetadataCache::thumbnail_path(&dirs, 20).exists());
    }
}
