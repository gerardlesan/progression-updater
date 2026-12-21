use crate::model::ids::PackageId;
pub use crate::model::meta::{ChangeKind, WorkshopItemMeta};
use crate::util::atomic_fs::{atomic_write, atomic_write_with, sweep_orphaned_tmps};
use crate::platform::paths::AppDirs;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(test)]
use uuid::Uuid;

static CACHE_IO_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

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

/// Moves a corrupt persistent file aside so it is never silently lost on the next write.
fn quarantine_corrupt_file(path: &Path, kind: &str, err: &dyn std::fmt::Display) {
    let ts = Utc::now().timestamp_millis();
    let base_name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut backup = path.with_file_name(format!("{base_name}.corrupt-{ts}"));
    let mut suffix = 1u32;
    while backup.exists() {
        backup = path.with_file_name(format!("{base_name}.corrupt-{ts}-{suffix}"));
        suffix = suffix.saturating_add(1);
    }
    match fs::rename(path, &backup) {
        Ok(()) => tracing::warn!(
            "Corrupt {kind} at {} ({err}); moved aside to {}",
            path.display(),
            backup.display()
        ),
        Err(move_err) => tracing::warn!(
            "Corrupt {kind} at {} ({err}); failed to quarantine backup ({move_err})",
            path.display()
        ),
    }
}

fn read_text_if_exists(path: &Path, kind: &str) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed reading {kind} {}", path.display())),
    }
}

impl HiddenStore {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.hidden_file();
        let Some(raw) = read_text_if_exists(&path, "hidden store")? else {
            return Ok(Self::default());
        };
        match serde_json::from_str(&raw) {
            Ok(store) => Ok(store),
            Err(e) => {
                quarantine_corrupt_file(&path, "hidden store", &e);
                Ok(Self::default())
            }
        }
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.hidden_file();
        let json = serde_json::to_string_pretty(self)?;
        atomic_write(&path, json.as_bytes(), true)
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
    pub package_id: Option<PackageId>,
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
    pub fn pending_rollback_count(&self) -> usize {
        self.blocks.iter().map(UpdateBlock::pending_rollback_count).sum()
    }

    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.history_file();
        let Some(raw) = read_text_if_exists(&path, "history store")? else {
            return Ok(Self::default());
        };
        let mut store: Self = match serde_json::from_str(&raw) {
            Ok(store) => store,
            Err(e) => {
                quarantine_corrupt_file(&path, "history store", &e);
                return Ok(Self::default());
            }
        };
        store.blocks.retain(|b| b.pending_rollback_count() > 0);
        Ok(store)
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.history_file();
        let json = serde_json::to_string_pretty(self)?;
        atomic_write(&path, json.as_bytes(), true)
            .with_context(|| format!("failed writing history store {}", path.display()))?;
        Ok(())
    }

    #[cfg(test)]
    pub fn record_apply(&mut self, items: Vec<HistoryItem>) -> Option<String> {
        self.record_block(BlockKind::Apply, items)
    }

    #[cfg(test)]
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

    /// Appends one completed item to an existing block `block_id` (or creates it at
    /// index 0 on the first item). Used by incremental per-mod checkpoints so a
    /// forced kill mid-sync never loses already-completed changes from Recent.
    pub fn append_to_block(&mut self, block_id: &str, kind: BlockKind, item: HistoryItem) {
        if let Some(block) = self.blocks.iter_mut().find(|b| b.id == block_id) {
            if !block.items.iter().any(|i| i.workshop_id == item.workshop_id) {
                block.items.push(item);
            }
            return;
        }
        self.blocks.insert(
            0,
            UpdateBlock {
                id: block_id.to_string(),
                timestamp: Utc::now(),
                kind,
                source_block_id: None,
                items: vec![item],
            },
        );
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataCache {
    pub items: HashMap<u64, Arc<WorkshopItemMeta>>,
    /// Workshop IDs verified dead/unlisted (`result != 1`) with the check timestamp,
    /// so warm startups skip re-querying dead entries on every launch.
    #[serde(default)]
    pub dead_ids: HashMap<u64, DateTime<Utc>>,
}

impl MetadataCache {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.metadata_cache_file();
        match File::open(&path) {
            Ok(file) => {
                let decoder = GzDecoder::new(BufReader::new(file));
                return match serde_json::from_reader(decoder) {
                    Ok(cache) => Ok(cache),
                    Err(e) => {
                        quarantine_corrupt_file(&path, "metadata cache", &e);
                        Ok(Self::default())
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("failed opening metadata cache {}", path.display()));
            }
        }
        let legacy = dirs.legacy_metadata_cache_file();
        match File::open(&legacy) {
            Ok(file) => {
                let reader = BufReader::new(file);
                match serde_json::from_reader(reader) {
                    Ok(cache) => Ok(cache),
                    Err(e) => {
                        quarantine_corrupt_file(&legacy, "legacy metadata cache", &e);
                        Ok(Self::default())
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e)
                .with_context(|| format!("failed opening metadata cache {}", legacy.display())),
        }
    }

    /// Saves the cache atomically under `CACHE_IO_LOCK` so concurrent background
    /// writers never collide on temp files or corrupt `metadata.json`.
    #[cfg(test)]
    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        let _guard = CACHE_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.save_unlocked(dirs)
    }

    /// Loads the latest on-disk cache under `CACHE_IO_LOCK`, runs `mutate`, and
    /// atomically writes it back only when `mutate` returns `true`. Prevents
    /// background pruning or hover fetches from clobbering each other's updates.
    pub fn update_on_disk<F>(dirs: &AppDirs, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut Self) -> bool,
    {
        let _guard = CACHE_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut disk = Self::load(dirs)?;
        if mutate(&mut disk) {
            disk.save_unlocked(dirs)?;
        }
        Ok(())
    }

    fn save_unlocked(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.metadata_cache_file();
        atomic_write_with(&path, false, |file| {
            let mut encoder = GzEncoder::new(BufWriter::new(file), Compression::default());
            serde_json::to_writer(&mut encoder, self)?;
            let mut writer = encoder.finish()?;
            writer.flush()?;
            Ok(())
        })
        .with_context(|| format!("failed writing metadata cache {}", path.display()))?;
        let _ = fs::remove_file(dirs.legacy_metadata_cache_file());
        Ok(())
    }

    /// Removes metadata, dead-ID markers, cached thumbnails for Workshop IDs that
    /// are no longer referenced anywhere, and any orphaned `*.tmp` files left by
    /// previously killed runs. Returns `(pruned_meta, pruned_thumbs)`.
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

        // Sweep any leftover `.tmp` files from prior crashed/SIGKILL'd runs.
        let _ = sweep_orphaned_tmps(&dirs.config_dir);
        let _ = sweep_orphaned_tmps(&dirs.data_dir);
        let _ = sweep_orphaned_tmps(&dirs.cache_dir);
        let _ = sweep_orphaned_tmps(&dirs.thumbnails_dir);

        let mut pruned_thumbs = 0usize;
        if let Ok(entries) = fs::read_dir(&dirs.thumbnails_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
                    continue;
                }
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
                Arc::new(WorkshopItemMeta {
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
                    creator_name: None,
                    content_manifest: None,
                    fetched_at: now,
                }),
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

    #[test]
    fn incremental_append_groups_items_into_one_block_and_merges_cache_safely() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        dirs.ensure_all().unwrap();

        let mut hist = HistoryStore::default();
        hist.append_to_block(
            "run-1",
            BlockKind::Delete,
            HistoryItem {
                workshop_id: 1,
                package_id: Some("a.one".into()),
                title: "One".into(),
                action: ChangeKind::Remove,
                rolled_back: false,
                rolled_back_at: None,
            },
        );
        hist.append_to_block(
            "run-1",
            BlockKind::Delete,
            HistoryItem {
                workshop_id: 2,
                package_id: Some("b.two".into()),
                title: "Two".into(),
                action: ChangeKind::Remove,
                rolled_back: false,
                rolled_back_at: None,
            },
        );
        assert_eq!(hist.blocks.len(), 1);
        assert_eq!(hist.blocks[0].items.len(), 2);

        // Concurrent-style merge: initial item 100 on disk is preserved when update_on_disk adds 200
        let now = Utc::now();
        let make_meta = |wid: u64| {
            Arc::new(WorkshopItemMeta {
                workshop_id: wid,
                title: format!("Mod {wid}"),
                description: String::new(),
                preview_url: None,
                file_size: 10,
                time_updated: 1,
                time_created: 1,
                subscriptions: 1,
                tags: vec![],
                creator_steam_id: None,
                creator_name: None,
                content_manifest: None,
                fetched_at: now,
            })
        };
        let mut initial = MetadataCache::default();
        initial.items.insert(100, make_meta(100));
        initial.save(&dirs).unwrap();

        MetadataCache::update_on_disk(&dirs, |disk| {
            disk.items.insert(200, make_meta(200));
            true
        })
        .unwrap();

        let reloaded = MetadataCache::load(&dirs).unwrap();
        assert!(reloaded.items.contains_key(&100));
        assert!(reloaded.items.contains_key(&200));
    }

    #[test]
    fn metadata_cache_compresses_and_migrates_legacy_uncompressed_file() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        dirs.ensure_all().unwrap();

        let now = Utc::now();
        let mut legacy = MetadataCache::default();
        legacy.items.insert(
            42,
            Arc::new(WorkshopItemMeta {
                workshop_id: 42,
                title: "Big Mod".into(),
                description: "Detailed RimWorld mod description. ".repeat(200),
                preview_url: None,
                file_size: 1024,
                time_updated: 1_700_000_000,
                time_created: 1_700_000_000,
                subscriptions: 500,
                tags: vec!["1.5".into(), "Mod".into()],
                creator_steam_id: None,
                creator_name: None,
                content_manifest: None,
                fetched_at: now,
            }),
        );
        let raw_json = serde_json::to_vec(&legacy).unwrap();
        fs::write(dirs.legacy_metadata_cache_file(), &raw_json).unwrap();

        // Loads seamlessly from legacy uncompressed metadata.json.
        let loaded = MetadataCache::load(&dirs).unwrap();
        assert_eq!(loaded.items[&42].title, "Big Mod");
        assert_eq!(loaded.items[&42].description, legacy.items[&42].description);

        // Saving writes gzip-compressed metadata.json.gz and removes the legacy file.
        loaded.save(&dirs).unwrap();
        assert!(dirs.metadata_cache_file().is_file());
        assert!(!dirs.legacy_metadata_cache_file().exists());
        let gz_size = fs::metadata(dirs.metadata_cache_file()).unwrap().len() as usize;
        assert!(
            gz_size < raw_json.len() / 2,
            "expected gzipped cache ({gz_size} B) to be well under raw JSON ({} B)",
            raw_json.len()
        );

        let reloaded = MetadataCache::load(&dirs).unwrap();
        assert_eq!(reloaded.items[&42].description, legacy.items[&42].description);
    }

    #[test]
    fn corrupt_history_and_hidden_files_are_quarantined_instead_of_silently_erased() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());
        dirs.ensure_all().unwrap();
        fs::write(dirs.history_file(), "{ not valid json").unwrap();
        fs::write(dirs.hidden_file(), "broken").unwrap();

        let hist = HistoryStore::load(&dirs).unwrap();
        assert!(hist.blocks.is_empty());
        let hidden = HiddenStore::load(&dirs).unwrap();
        assert!(hidden.entries.is_empty());

        let quarantined: Vec<String> = fs::read_dir(&dirs.data_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".corrupt-"))
            .collect();
        assert_eq!(quarantined.len(), 2, "expected both corrupt files quarantined: {quarantined:?}");

        // Two rapid corruptions of the same file within the same millisecond must keep both backups.
        fs::write(dirs.history_file(), "{ broken 2").unwrap();
        let _ = HistoryStore::load(&dirs).unwrap();
        fs::write(dirs.history_file(), "{ broken 3").unwrap();
        let _ = HistoryStore::load(&dirs).unwrap();
        let history_backups: Vec<String> = fs::read_dir(&dirs.data_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("history.json.corrupt-"))
            .collect();
        assert_eq!(
            history_backups.len(),
            3,
            "rapid consecutive corruptions must never overwrite prior quarantine backups: {history_backups:?}"
        );
    }
}
