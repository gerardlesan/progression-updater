use crate::platform::paths::{AppDirs, ResolvedPaths};
use crate::rimworld::local_mods::LocalModIndex;
use crate::rimworld::mods_config::{LoadOrderContext, ModsConfig};
use crate::platform::process::RuntimeGuardStatus;
use crate::core::progress::{BATCH, BatchEstimate, STEAM_OPEN, SYNC_FINISH, SYNC_PREPARE, UPDATE_CHECK};
use crate::core::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore, WorkshopItemMeta};
use anyhow::{Result, bail};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};

mod apply;
mod delete;
pub use apply::execute_sync;
pub use delete::execute_permanent_delete;

const DELETE_POOL_THREADS: usize = 4;

#[derive(Debug, Clone)]
pub struct SyncActionItem {
    pub workshop_id: u64,
    pub title: String,
    pub action: ChangeKind,
    /// If part of a rollback, remembers which history block this item came from.
    pub source_block_id: Option<String>,
    /// Whether `ChangeKind::Add` should also insert the mod into `ModsConfig.xml`.
    /// False when rolling back a permanently deleted disabled mod so it returns to Disabled.
    pub activate_on_add: bool,
}

#[derive(Debug, Clone)]
pub struct DeleteTarget {
    pub package_id: String,
    pub title: String,
    pub workshop_id: Option<u64>,
    pub folder_path: std::path::PathBuf,
}

/// Stages of an Apply or Rollback, with the piggybacked update check first when there is one.
pub fn sync_stages(check_updates: bool) -> Vec<&'static str> {
    let mut stages = Vec::with_capacity(5);
    if check_updates {
        stages.push(UPDATE_CHECK);
    }
    stages.extend([SYNC_PREPARE, STEAM_OPEN, BATCH, SYNC_FINISH]);
    stages
}

/// Expected seconds of the Steam batch for `items` plus `updates`.
pub fn sync_batch_secs(est: &BatchEstimate, items: &[SyncActionItem], updates: &[u64]) -> f32 {
    let removals = items.iter().filter(|i| i.action == ChangeKind::Remove).count();
    let installs: Vec<u64> = items
        .iter()
        .filter(|i| i.action == ChangeKind::Add)
        .map(|i| i.workshop_id)
        .collect();
    est.batch_secs(removals, &installs, updates)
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

#[derive(Debug, Clone, Default)]
pub struct SyncOutcome {
    pub succeeded: Vec<HistoryItem>,
    pub failed: HashMap<u64, String>,
    pub backup_path: Option<String>,
    /// Outdated Workshop mods updated inside the same Steamworks session (when
    /// an automatic update piggybacked on Apply).
    pub updated_mods: Vec<(u64, String)>,
    /// Workshop IDs that Steam reported as already current during a piggybacked update.
    pub already_current_updates: Vec<u64>,
    pub failed_updates: Vec<(u64, String, String)>,
}

/// Spawns up to `DELETE_POOL_THREADS` scoped workers pulling tasks from one channel.
pub(super) fn spawn_scoped_pool<'scope, 'env, T, F>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    max_tasks: usize,
    handle: F,
) -> mpsc::Sender<T>
where
    T: Send + 'scope,
    F: Fn(T) + Send + Sync + 'scope,
{
    let (tx, rx) = mpsc::channel::<T>();
    let rx = Arc::new(Mutex::new(rx));
    let handle = Arc::new(handle);
    for _ in 0..max_tasks.min(DELETE_POOL_THREADS) {
        let rx = Arc::clone(&rx);
        let handle = Arc::clone(&handle);
        scope.spawn(move || {
            loop {
                let task = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok(task) = task else { break };
                handle(task);
            }
        });
    }
    tx
}

/// Scans local mods and drops any already-removed Workshop IDs so folders still
/// being deleted on background threads can never inject stale ordering hints.
pub(super) fn build_order_context(
    paths: &ResolvedPaths,
    mods_cfg: &ModsConfig,
    target_ver: Option<&str>,
    removed_wids: &HashSet<u64>,
) -> LoadOrderContext {
    let mut local_index = LocalModIndex::scan_for_version(paths, target_ver);
    if !removed_wids.is_empty() {
        local_index.by_workshop_id.retain(|wid, _| !removed_wids.contains(wid));
        local_index
            .by_package_id
            .retain(|_, info| info.workshop_id.is_none_or(|w| !removed_wids.contains(&w)));
    }
    LoadOrderContext::build(mods_cfg, &local_index)
}

/// Package IDs of removals that another installed copy, not removed in this run,
/// also provides. Their `ModsConfig.xml` entry stays: it enables that copy.
pub(super) fn shared_removal_package_ids(
    paths: &ResolvedPaths,
    items: &[SyncActionItem],
    removal_pkg_ids: &HashMap<u64, String>,
) -> HashSet<String> {
    if removal_pkg_ids.is_empty() {
        return HashSet::new();
    }
    let removing: HashSet<u64> = items
        .iter()
        .filter(|i| i.action == ChangeKind::Remove)
        .map(|i| i.workshop_id)
        .collect();
    let index = LocalModIndex::scan(paths);
    removal_pkg_ids
        .iter()
        .filter(|(wid, _)| {
            index
                .by_workshop_id
                .get(wid)
                .is_some_and(|info| index.staying_copy(info, |w| removing.contains(&w)).is_some())
        })
        .map(|(_, pkg)| pkg.clone())
        .collect()
}

pub(super) fn record_sync_history(
    history: &mut HistoryStore,
    is_rollback: bool,
    run_block_id: &str,
    item: &SyncActionItem,
    package_id: Option<String>,
    action: ChangeKind,
) -> (HistoryItem, bool) {
    let hist_item = HistoryItem {
        workshop_id: item.workshop_id,
        package_id,
        title: item.title.clone(),
        action,
        rolled_back: false,
        rolled_back_at: None,
    };
    let dirty = if is_rollback {
        if let Some(src_bid) = &item.source_block_id {
            history.record_rollback(&[(src_bid.clone(), item.workshop_id)], vec![hist_item.clone()]);
            true
        } else {
            false
        }
    } else {
        history.append_to_block(run_block_id, BlockKind::Apply, hist_item.clone());
        true
    };
    (hist_item, dirty)
}

/// Runs Apply or Rollback atomically per mod (and any piggybacked Workshop
/// updates in the same Steamworks helper session):
/// 1. Checks process guards (Steam running, RimWorld & RimSort closed).
/// Disables active mods in `ModsConfig.xml` in one write (files and Steam subscriptions stay on disk).
pub fn disable_mods_in_config(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    package_ids: &[String],
) -> Result<()> {
    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_config() {
        bail!("{reason}");
    }
    let mut cfg = ModsConfig::load(&paths.mods_config_path)?;
    for package_id in package_ids {
        cfg.remove_package(package_id)?;
    }
    cfg.save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?;
    Ok(())
}

/// Re-enables disabled on-disk mods into `ModsConfig.xml` in one write, using
/// full forward + reverse `About.xml` rules, `LoadThemLast` bounds, and tiered placement.
pub fn reenable_mods_in_config(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    hints: &[crate::rimworld::mods_config::ModOrderHints],
    local_index: &LocalModIndex,
) -> Result<()> {
    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_config() {
        bail!("{reason}");
    }
    let mut cfg = ModsConfig::load(&paths.mods_config_path)?;
    let mut ctx = LoadOrderContext::build(&cfg, local_index);
    for hint in hints {
        cfg.insert_with_context(hint, &mut ctx);
    }
    cfg.save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?;
    Ok(())
}


#[cfg(test)]
mod tests;
