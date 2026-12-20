use crate::config::{AppDirs, ResolvedPaths};
use crate::local_mods::{
    LocalModIndex, ModSource, parse_mod_folder, parse_mod_folder_for_version,
};
use crate::mods_config::{LoadOrderContext, ModOrderHints, ModsConfig};
use crate::process_guard::RuntimeGuardStatus;
use crate::progress::{
    self, BATCH, BatchEstimate, DELETE_FINISH, Progress, STEAM_OPEN, SYNC_FINISH, SYNC_PREPARE,
    Tracker, UPDATE_CHECK,
};
use crate::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore};
use crate::steam_ugc::{SteamUgcSession, SyncBatchEvent, SyncBatchSpec};
use crate::state_store::WorkshopItemMeta;
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use uuid::Uuid;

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
fn spawn_scoped_pool<'scope, 'env, T, F>(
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
fn build_order_context(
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
fn shared_removal_package_ids(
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

fn record_sync_history(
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
/// 2. Reads `About.xml` for every Removal *before* unsubscribing so we know its `packageId`.
/// 3. Runs removals, installations, and updates simultaneously in one `sync_batch`.
/// 4. Flushes `ModsConfig.xml` + `history.json` once per poll tick for crash-safe
///    checkpoints, then cleans up any leftover unsubscribed folders after the
///    Steamworks session closes so Steam's active download/delta-chunk jobs never
///    lose files mid-run.
///
/// `tracker` holds the stages from [`sync_stages`]; `estimate` weights the batch.
pub fn execute_sync(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    items: &[SyncActionItem],
    extra_updates: &[(u64, String)],
    is_rollback: bool,
    estimate: BatchEstimate,
    tracker: &mut Tracker,
) -> Result<SyncOutcome> {
    if items.is_empty() && extra_updates.is_empty() {
        return Ok(SyncOutcome::default());
    }

    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_sync() {
        bail!("{reason}");
    }

    const OPENING: &str = "Reading mod metadata & initializing Steam…";
    tracker.enter(SYNC_PREPARE, OPENING);

    // Read removed mods' About.xml before unsubscribing, since Steam deletes the folder.
    let mut removal_pkg_ids: HashMap<u64, String> = HashMap::new();
    for item in items {
        if item.action == ChangeKind::Remove {
            let mod_dir = paths.workshop_content_dir.join(item.workshop_id.to_string());
            if let Some(info) =
                parse_mod_folder(&mod_dir, ModSource::Workshop, Some(item.workshop_id))
            {
                removal_pkg_ids.insert(item.workshop_id, info.package_id);
            }
        }
    }
    let shared_pkg_ids = shared_removal_package_ids(paths, items, &removal_pkg_ids);

    tracker.enter_keep_label(STEAM_OPEN);
    let session = SteamUgcSession::open(&paths.steam_api_so_path)
        .context("could not initialize Steamworks UGC session")?;

    let mut mods_cfg = ModsConfig::load(&paths.mods_config_path)?;
    let target_ver = mods_cfg.major_minor();
    let mut history = HistoryStore::load(dirs).unwrap_or_default();
    let run_block_id = Uuid::new_v4().to_string();
    let mut backup_path: Option<String> = None;
    let mut succeeded_history: Vec<HistoryItem> = Vec::new();
    let mut failed: HashMap<u64, String> = HashMap::new();
    let mut updated_mods: Vec<(u64, String)> = Vec::new();
    let mut already_current_updates: Vec<u64> = Vec::new();
    let mut failed_updates: Vec<(u64, String, String)> = Vec::new();
    let mut fatal_io_error: Option<anyhow::Error> = None;

    let mut remove_by_wid: HashMap<u64, &SyncActionItem> = HashMap::new();
    let mut remove_batch: Vec<(u64, String)> = Vec::new();
    let mut add_by_wid: HashMap<u64, &SyncActionItem> = HashMap::new();
    let mut add_batch: Vec<(u64, String)> = Vec::new();
    let mut touched_wids: HashSet<u64> = HashSet::new();

    for item in items {
        touched_wids.insert(item.workshop_id);
        match item.action {
            ChangeKind::Remove => {
                remove_by_wid.insert(item.workshop_id, item);
                remove_batch.push((item.workshop_id, item.title.clone()));
            }
            ChangeKind::Add => {
                add_by_wid.insert(item.workshop_id, item);
                add_batch.push((item.workshop_id, item.title.clone()));
            }
        }
    }

    // Never queue an update for a mod we are already installing or removing.
    let update_batch: Vec<(u64, String)> = extra_updates
        .iter()
        .filter(|(wid, _)| !touched_wids.contains(wid))
        .cloned()
        .collect();
    let update_titles: HashMap<u64, String> = update_batch.iter().cloned().collect();
    let update_wids: Vec<u64> = update_batch.iter().map(|(w, _)| *w).collect();
    tracker.set_secs(BATCH, sync_batch_secs(&estimate, items, &update_wids));

    let has_activations = add_by_wid.values().any(|i| i.activate_on_add);
    let mut removals_remaining = remove_batch.len();
    let mut removed_wids: HashSet<u64> = HashSet::new();
    let mut order_ctx: Option<LoadOrderContext> = None;
    let mut deferred_activations: Vec<ModOrderHints> = Vec::new();
    let mut mods_cfg_dirty = false;
    let mut history_dirty = false;

    let flush_pending_state = |mods_cfg: &mut ModsConfig,
                               history: &HistoryStore,
                               mods_cfg_dirty: &mut bool,
                               history_dirty: &mut bool,
                               backup_path: &mut Option<String>|
     -> Result<()> {
        if *mods_cfg_dirty {
            if backup_path.is_none() {
                *backup_path = mods_cfg
                    .save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?
                    .map(|p| p.display().to_string());
            } else {
                mods_cfg.save_without_backup(&paths.mods_config_path)?;
            }
            *mods_cfg_dirty = false;
        }
        if *history_dirty {
            history.save(dirs)?;
            *history_dirty = false;
        }
        Ok(())
    };

    let apply_activations = |order_ctx: &mut Option<LoadOrderContext>,
                             deferred: &mut Vec<ModOrderHints>,
                             mods_cfg: &mut ModsConfig,
                             mods_cfg_dirty: &mut bool,
                             removed_wids: &HashSet<u64>| {
        if !has_activations || deferred.is_empty() {
            return;
        }
        let ctx = order_ctx.get_or_insert_with(|| {
            build_order_context(paths, mods_cfg, target_ver.as_deref(), removed_wids)
        });
        for hints in deferred.drain(..) {
            if mods_cfg.insert_with_context(&hints, ctx) {
                *mods_cfg_dirty = true;
            }
        }
    };

    let mut dirs_to_cleanup: Vec<PathBuf> = Vec::new();
    let spec = SyncBatchSpec {
        removals: &remove_batch,
        installs: &add_batch,
        updates: &update_batch,
        workshop_content_dir: Some(&paths.workshop_content_dir),
        uninstall_timeout: Duration::from_secs(45),
        install_timeout: Duration::from_secs(180),
        update_timeout: Duration::from_secs(120),
        estimate,
    };
    tracker.enter_keep_label(BATCH);
    let stats = session.sync_batch(
        &spec,
        |step, label| tracker.step(step, label),
        |ev| match ev {
            SyncBatchEvent::RemovalDone(wid, res) => {
                removals_remaining = removals_remaining.saturating_sub(1);
                let Some(item) = remove_by_wid.get(&wid) else {
                    return;
                };
                match res {
                    Ok(()) => {
                        removed_wids.insert(wid);
                        // Defer filesystem cleanup until after Steam finishes all
                        // downloads in this session; deleting an unsubscribed folder
                        // mid-batch can cause Steam's delta chunk reader to fail
                        // (File Not Found) and trigger a full workshop validation.
                        dirs_to_cleanup.push(paths.workshop_content_dir.join(wid.to_string()));
                        let pkg = removal_pkg_ids.get(&wid).cloned();
                        if let Some(pkg_id) = &pkg
                            && !shared_pkg_ids.contains(pkg_id)
                            && mods_cfg.remove_package(pkg_id).unwrap_or(false)
                        {
                            mods_cfg_dirty = true;
                        }
                        let (hist_item, dirty) = record_sync_history(
                            &mut history,
                            is_rollback,
                            &run_block_id,
                            item,
                            pkg,
                            ChangeKind::Remove,
                        );
                        history_dirty |= dirty;
                        succeeded_history.push(hist_item);
                    }
                    Err(e) => {
                        failed.insert(wid, e.to_string());
                    }
                }
                if removals_remaining == 0 {
                    apply_activations(
                        &mut order_ctx,
                        &mut deferred_activations,
                        &mut mods_cfg,
                        &mut mods_cfg_dirty,
                        &removed_wids,
                    );
                }
            }
            SyncBatchEvent::InstallDone(wid, res) => {
                let Some(item) = add_by_wid.get(&wid) else {
                    return;
                };
                match res {
                    Ok(()) => {
                        let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                        let parsed = parse_mod_folder_for_version(
                            &mod_dir,
                            ModSource::Workshop,
                            Some(wid),
                            target_ver.as_deref(),
                        );
                        let pkg = parsed.as_ref().map(|p| p.package_id.clone());
                        if item.activate_on_add
                            && let Some(info) = &parsed
                        {
                            deferred_activations.push(info.order_hints());
                            if removals_remaining == 0 {
                                apply_activations(
                                    &mut order_ctx,
                                    &mut deferred_activations,
                                    &mut mods_cfg,
                                    &mut mods_cfg_dirty,
                                    &removed_wids,
                                );
                            }
                        }
                        let (hist_item, dirty) = record_sync_history(
                            &mut history,
                            is_rollback,
                            &run_block_id,
                            item,
                            pkg,
                            ChangeKind::Add,
                        );
                        history_dirty |= dirty;
                        succeeded_history.push(hist_item);
                    }
                    Err(e) => {
                        failed.insert(wid, e.to_string());
                    }
                }
            }
            SyncBatchEvent::UpdateDone(wid, res) => {
                let title = update_titles
                    .get(&wid)
                    .cloned()
                    .unwrap_or_else(|| wid.to_string());
                match res {
                    Ok(true) => updated_mods.push((wid, title)),
                    Ok(false) => already_current_updates.push(wid),
                    Err(e) => failed_updates.push((wid, title, format!("{e:#}"))),
                }
            }
            SyncBatchEvent::TickFlush => {
                if fatal_io_error.is_none()
                    && let Err(e) = flush_pending_state(
                        &mut mods_cfg,
                        &history,
                        &mut mods_cfg_dirty,
                        &mut history_dirty,
                        &mut backup_path,
                    )
                {
                    fatal_io_error = Some(e);
                }
            }
        },
    );

    tracker.enter(SYNC_FINISH, "Flushing Steam callbacks…");
    // Apply any activations still buffered and perform a guaranteed final flush.
    apply_activations(
        &mut order_ctx,
        &mut deferred_activations,
        &mut mods_cfg,
        &mut mods_cfg_dirty,
        &removed_wids,
    );
    if fatal_io_error.is_none()
        && let Err(e) = flush_pending_state(
            &mut mods_cfg,
            &history,
            &mut mods_cfg_dirty,
            &mut history_dirty,
            &mut backup_path,
        )
    {
        fatal_io_error = Some(e);
    }

    if let Some(err) = fatal_io_error {
        return Err(err);
    }

    drop(session);

    if !dirs_to_cleanup.is_empty() {
        std::thread::scope(|scope| {
            let del_tx = spawn_scoped_pool(scope, dirs_to_cleanup.len(), |dir: PathBuf| {
                if dir.exists() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            });
            for dir in dirs_to_cleanup {
                let _ = del_tx.send(dir);
            }
            drop(del_tx);
        });
    }

    tracker.complete(if failed.is_empty() {
        "Done!".to_string()
    } else {
        format!("Completed with {} failure(s)", failed.len())
    });
    if failed.is_empty() && failed_updates.is_empty() {
        let mut samples = tracker.measured();
        samples.extend(stats.measured(&spec.estimate));
        progress::learn(dirs, &samples);
    }

    Ok(SyncOutcome {
        succeeded: succeeded_history,
        failed,
        backup_path,
        updated_mods,
        already_current_updates,
        failed_updates,
    })
}

/// Permanently deletes disabled mods from disk.
/// Workshop mods are unsubscribed via Steamworks, removed from disk, and recorded
/// as a `BlockKind::Delete` block in Recent history with their Steam Workshop ID
/// so rolling back downloads them again.
pub fn execute_permanent_delete(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    targets: &[DeleteTarget],
    emit: impl FnMut(Progress) + Send + 'static,
) -> Result<SyncOutcome> {
    if targets.is_empty() {
        return Ok(SyncOutcome::default());
    }

    let guard = RuntimeGuardStatus::probe();
    let has_workshop = targets.iter().any(|t| t.workshop_id.is_some());
    if has_workshop {
        if let Some(reason) = guard.block_reason_for_sync() {
            bail!("{reason}");
        }
    } else if let Some(reason) = guard.block_reason_for_config() {
        bail!("{reason}");
    }

    let timings = progress::timings(dirs);
    let estimate = BatchEstimate::from_timings(&timings, HashMap::new());
    let ws_count = targets.iter().filter(|t| t.workshop_id.is_some()).count();
    let stages: &[&'static str] = if has_workshop {
        &[SYNC_PREPARE, STEAM_OPEN, BATCH, DELETE_FINISH]
    } else {
        &[SYNC_PREPARE, DELETE_FINISH]
    };
    let mut tracker = Tracker::new(&timings, stages, emit);
    tracker.set_secs(BATCH, estimate.batch_secs(ws_count, &[], &[]));
    tracker.enter(SYNC_PREPARE, "Preparing permanent deletion…");
    if has_workshop {
        tracker.enter_keep_label(STEAM_OPEN);
    }

    let session = if has_workshop {
        Some(
            SteamUgcSession::open(&paths.steam_api_so_path)
                .context("could not initialize Steamworks UGC session")?,
        )
    } else {
        None
    };

    let mut deleted_workshop: Vec<HistoryItem> = Vec::new();
    let mut history = HistoryStore::load(dirs).unwrap_or_default();
    let delete_block_id = Uuid::new_v4().to_string();
    let mut failed: HashMap<u64, String> = HashMap::new();
    let mut local_errors: Vec<String> = Vec::new();
    let mut fatal_io_error: Option<anyhow::Error> = None;

    let mut ws_by_wid: HashMap<u64, &DeleteTarget> = HashMap::new();
    let mut ws_batch: Vec<(u64, String)> = Vec::new();
    let mut local_targets: Vec<&DeleteTarget> = Vec::new();
    for target in targets {
        if let Some(wid) = target.workshop_id {
            ws_by_wid.insert(wid, target);
            ws_batch.push((wid, target.title.clone()));
        } else {
            local_targets.push(target);
        }
    }

    // Run local deletions and Workshop unsubscribes + folder deletions concurrently,
    // flushing completed Workshop delete records to history.json on every TickFlush
    // so mid-batch crashes still keep rollback entries for already-deleted mods.
    let mut batch_stats = progress::BatchStats::default();
    let ws_results: Arc<Mutex<Vec<(u64, Result<()>)>>> = Arc::new(Mutex::new(Vec::new()));
    let local_err_bag: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let drain_and_flush_ws = |ws_results: &Mutex<Vec<(u64, Result<()>)>>,
                              history: &mut HistoryStore,
                              deleted_workshop: &mut Vec<HistoryItem>,
                              failed: &mut HashMap<u64, String>,
                              fatal_io_error: &mut Option<anyhow::Error>| {
        let mut dirty = false;
        let finished: Vec<(u64, Result<()>)> = ws_results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for (wid, disk_res) in finished {
            let Some(target) = ws_by_wid.get(&wid) else {
                continue;
            };
            match disk_res {
                Ok(()) => {
                    let hist_item = HistoryItem {
                        workshop_id: wid,
                        package_id: Some(target.package_id.clone()),
                        title: target.title.clone(),
                        action: ChangeKind::Remove,
                        rolled_back: false,
                        rolled_back_at: None,
                    };
                    history.append_to_block(&delete_block_id, BlockKind::Delete, hist_item.clone());
                    dirty = true;
                    deleted_workshop.push(hist_item);
                }
                Err(e) => {
                    failed.insert(wid, e.to_string());
                }
            }
        }
        if dirty
            && fatal_io_error.is_none()
            && let Err(e) = history.save(dirs)
        {
            *fatal_io_error = Some(e);
        }
    };

    std::thread::scope(|scope| {
        enum DeleteTask {
            Local { title: String, folder_path: PathBuf },
            Workshop { wid: u64, mod_dir: PathBuf },
        }

        let canonical_local_parent = std::fs::canonicalize(&paths.local_mods_dir).ok();
        let ws_res_ref = Arc::clone(&ws_results);
        let local_err_ref = Arc::clone(&local_err_bag);
        let del_tx = spawn_scoped_pool(scope, targets.len(), move |task: DeleteTask| match task {
            DeleteTask::Local { title, folder_path } => {
                let canonical_target = std::fs::canonicalize(&folder_path).ok();
                match (&canonical_local_parent, canonical_target) {
                    (Some(p), Some(dir)) if dir.starts_with(p) && dir != *p => {
                        if let Err(e) = std::fs::remove_dir_all(&dir) {
                            local_err_ref
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(format!("{title}: {e}"));
                        }
                    }
                    _ => {
                        local_err_ref
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(format!("{title}: refused to delete path outside RimWorld/Mods"));
                    }
                }
            }
            DeleteTask::Workshop { wid, mod_dir } => {
                let disk_res = if mod_dir.exists() {
                    std::fs::remove_dir_all(&mod_dir)
                        .with_context(|| format!("failed deleting {}", mod_dir.display()))
                } else {
                    Ok(())
                };
                ws_res_ref
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((wid, disk_res));
            }
        });

        let local_label = format!("Deleting {} local mod folder(s)…", local_targets.len());
        if !local_targets.is_empty() {
            for target in &local_targets {
                let _ = del_tx.send(DeleteTask::Local {
                    title: target.title.clone(),
                    folder_path: target.folder_path.clone(),
                });
            }
        }

        if !ws_batch.is_empty() {
            let sess = session
                .as_ref()
                .expect("Steam session opened for workshop targets");
            let spec = SyncBatchSpec {
                removals: &ws_batch,
                installs: &[],
                updates: &[],
                workshop_content_dir: Some(&paths.workshop_content_dir),
                uninstall_timeout: Duration::from_secs(45),
                install_timeout: Duration::from_secs(45),
                update_timeout: Duration::from_secs(45),
                estimate: estimate.clone(),
            };
            tracker.enter_keep_label(BATCH);
            batch_stats = sess.sync_batch(
                &spec,
                |step, label| tracker.step(step, label),
                |ev| match ev {
                    SyncBatchEvent::RemovalDone(wid, Ok(())) => {
                        let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                        let _ = del_tx.send(DeleteTask::Workshop { wid, mod_dir });
                    }
                    SyncBatchEvent::RemovalDone(wid, Err(e)) => {
                        failed.insert(wid, e.to_string());
                    }
                    SyncBatchEvent::TickFlush => {
                        drain_and_flush_ws(
                            &ws_results,
                            &mut history,
                            &mut deleted_workshop,
                            &mut failed,
                            &mut fatal_io_error,
                        );
                    }
                    _ => {}
                },
            );
        }

        if local_targets.is_empty() || !ws_batch.is_empty() {
            tracker.enter(DELETE_FINISH, "Deleting from disk…");
        } else {
            tracker.enter(DELETE_FINISH, local_label);
        }
        drop(del_tx);
    });

    local_errors.extend(
        local_err_bag
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..),
    );
    drain_and_flush_ws(
        &ws_results,
        &mut history,
        &mut deleted_workshop,
        &mut failed,
        &mut fatal_io_error,
    );

    if let Some(err) = fatal_io_error {
        return Err(err);
    }

    drop(session);

    if !local_errors.is_empty() && deleted_workshop.is_empty() && failed.is_empty() {
        bail!("{}", local_errors.join("; "));
    }

    tracker.complete(if failed.is_empty() {
        "Done!".to_string()
    } else {
        format!("Completed with {} failure(s)", failed.len())
    });
    if failed.is_empty() && local_errors.is_empty() {
        let mut samples = tracker.measured();
        samples.extend(batch_stats.measured(&estimate));
        progress::learn(dirs, &samples);
    }

    Ok(SyncOutcome {
        succeeded: deleted_workshop,
        failed,
        ..SyncOutcome::default()
    })
}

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
    hints: &[crate::mods_config::ModOrderHints],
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
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn build_order_context_ignores_removed_workshop_folders_still_on_disk() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("workshop");
        let removed_about = ws.join("999").join("About");
        fs::create_dir_all(&removed_about).unwrap();
        // A removed mod that asks to load AFTER `mod.new` (reverse constraint pushing `mod.new` earlier).
        fs::write(
            removed_about.join("About.xml"),
            r#"<ModMetaData>
                <name>Removed</name>
                <packageId>mod.removed</packageId>
                <loadAfter><li>mod.new</li></loadAfter>
            </ModMetaData>"#,
        )
        .unwrap();

        let paths = ResolvedPaths {
            rimworld_dir: tmp.path().to_path_buf(),
            rimworld_data_dir: tmp.path().join("Data"),
            workshop_content_dir: ws,
            local_mods_dir: tmp.path().join("Mods"),
            mods_config_path: tmp.path().join("ModsConfig.xml"),
            saves_dir: tmp.path().join("Saves"),
            steam_api_so_path: tmp.path().join("libsteam_api.so"),
            steam_bin: "steam".into(),
        };

        let mut cfg_with_stale = ModsConfig {
            version: "1.5.4104".into(),
            active_mods: vec!["ludeon.rimworld".into(), "mod.removed".into()],
            known_expansions: vec![],
        };
        let mut cfg_filtered = cfg_with_stale.clone();
        let new_hints = ModOrderHints {
            package_id: "mod.new".into(),
            name: Some("Zeta Mod".into()),
            load_after: vec![],
            load_before: vec![],
        };

        // Without filtering 999, `mod.removed`'s loadAfter pushes `mod.new` before `mod.removed`.
        let mut ctx_stale = build_order_context(&paths, &cfg_with_stale, Some("1.5"), &HashSet::new());
        cfg_with_stale.insert_with_context(&new_hints, &mut ctx_stale);
        assert_eq!(cfg_with_stale.active_mods, vec!["ludeon.rimworld", "mod.new", "mod.removed"]);

        // With 999 in removed_wids, its lingering folder on disk is ignored.
        let removed = HashSet::from([999u64]);
        let mut ctx_clean = build_order_context(&paths, &cfg_filtered, Some("1.5"), &removed);
        cfg_filtered.insert_with_context(&new_hints, &mut ctx_clean);
        assert_eq!(cfg_filtered.active_mods, vec!["ludeon.rimworld", "mod.removed", "mod.new"]);
    }
}
