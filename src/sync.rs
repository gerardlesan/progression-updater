use crate::config::{AppDirs, ResolvedPaths};
use crate::local_mods::{
    LocalModIndex, ModSource, parse_mod_folder, parse_mod_folder_for_version,
};
use crate::mods_config::{LoadOrderContext, ModOrderHints, ModsConfig};
use crate::process_guard::RuntimeGuardStatus;
use crate::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore};
use crate::steam_ugc::{SteamUgcSession, SyncBatchEvent};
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

#[derive(Debug, Clone)]
pub struct SyncProgress {
    pub fraction: f32,
    pub label: String,
}

#[derive(Debug, Clone)]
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

/// Runs Apply or Rollback atomically per mod:
/// 1. Checks process guards (Steam running, RimWorld & RimSort closed).
/// 2. Reads `About.xml` for every Removal *before* unsubscribing so we know its `packageId`.
/// 3. Opens the Steamworks helper once and runs removals, installations, and any
///    piggybacked mod updates simultaneously with a concurrent RPC window and
///    batched helper polling.
/// 4. Offloads directory deletions to a background thread pool and flushes
///    `ModsConfig.xml` + `history.json` once per poll tick for crash-safe checkpoints
///    without per-mod disk rewrite storms.
pub fn execute_sync<F>(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    items: &[SyncActionItem],
    is_rollback: bool,
    on_progress: F,
) -> Result<SyncOutcome>
where
    F: FnMut(SyncProgress),
{
    execute_sync_with_updates(paths, dirs, items, &[], is_rollback, on_progress)
}

pub fn execute_sync_with_updates<F>(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    items: &[SyncActionItem],
    extra_updates: &[(u64, String)],
    is_rollback: bool,
    mut on_progress: F,
) -> Result<SyncOutcome>
where
    F: FnMut(SyncProgress),
{
    if items.is_empty() && extra_updates.is_empty() {
        return Ok(SyncOutcome {
            succeeded: Vec::new(),
            failed: HashMap::new(),
            backup_path: None,
            updated_mods: Vec::new(),
            already_current_updates: Vec::new(),
            failed_updates: Vec::new(),
        });
    }

    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_sync() {
        bail!("{reason}");
    }

    on_progress(SyncProgress {
        fraction: 0.02,
        label: "Reading mod metadata & initializing Steam…".into(),
    });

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

    let has_activations = add_by_wid.values().any(|i| i.activate_on_add);
    let mut removals_remaining = remove_batch.len();
    let mut order_ctx: Option<LoadOrderContext> = if has_activations && removals_remaining == 0 {
        let local_index = LocalModIndex::scan_for_version(paths, target_ver.as_deref());
        Some(LoadOrderContext::build(&mods_cfg, &local_index))
    } else {
        None
    };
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

    let apply_deferred_activations = |order_ctx: &mut Option<LoadOrderContext>,
                                      deferred: &mut Vec<ModOrderHints>,
                                      mods_cfg: &mut ModsConfig,
                                      mods_cfg_dirty: &mut bool| {
        if !has_activations || deferred.is_empty() {
            return;
        }
        let ctx = order_ctx.get_or_insert_with(|| {
            let local_index = LocalModIndex::scan_for_version(paths, target_ver.as_deref());
            LoadOrderContext::build(mods_cfg, &local_index)
        });
        for hints in deferred.drain(..) {
            if mods_cfg.insert_with_context(&hints, ctx) {
                *mods_cfg_dirty = true;
            }
        }
    };

    // Run removals, installations, and updates simultaneously while a small
    // scoped thread pool deletes removed Workshop folders in the background.
    std::thread::scope(|scope| {
        let (del_tx, del_rx) = mpsc::channel::<PathBuf>();
        let del_rx = Arc::new(Mutex::new(del_rx));
        let worker_count = remove_batch.len().min(DELETE_POOL_THREADS);
        for _ in 0..worker_count {
            let rx = Arc::clone(&del_rx);
            scope.spawn(move || {
                loop {
                    let path = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    let Ok(dir) = path else {
                        break;
                    };
                    if dir.exists() {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                }
            });
        }

        session.sync_batch(
            &remove_batch,
            &add_batch,
            &update_batch,
            &paths.workshop_content_dir,
            Duration::from_secs(45),
            Duration::from_secs(180),
            Duration::from_secs(120),
            |batch_frac, label| {
                let frac = (0.05 + batch_frac * 0.88).clamp(0.05, 0.93);
                on_progress(SyncProgress { fraction: frac, label });
            },
            |ev| match ev {
                SyncBatchEvent::RemovalDone(wid, res) => {
                    removals_remaining = removals_remaining.saturating_sub(1);
                    let Some(item) = remove_by_wid.get(&wid) else {
                        return;
                    };
                    match res {
                        Ok(()) => {
                            let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                            let _ = del_tx.send(mod_dir);
                            let pkg = removal_pkg_ids.get(&wid).cloned();
                            if let Some(pkg_id) = &pkg
                                && mods_cfg.remove_package(pkg_id).unwrap_or(false)
                            {
                                mods_cfg_dirty = true;
                            }
                            let hist_item = HistoryItem {
                                workshop_id: wid,
                                package_id: pkg,
                                title: item.title.clone(),
                                action: ChangeKind::Remove,
                                rolled_back: false,
                                rolled_back_at: None,
                            };
                            if is_rollback {
                                if let Some(src_bid) = &item.source_block_id {
                                    history.record_rollback(
                                        &[(src_bid.clone(), wid)],
                                        vec![hist_item.clone()],
                                    );
                                    history_dirty = true;
                                }
                            } else {
                                history.append_to_block(
                                    &run_block_id,
                                    BlockKind::Apply,
                                    hist_item.clone(),
                                );
                                history_dirty = true;
                            }
                            succeeded_history.push(hist_item);
                        }
                        Err(e) => {
                            failed.insert(wid, e.to_string());
                        }
                    }
                    if removals_remaining == 0 {
                        apply_deferred_activations(
                            &mut order_ctx,
                            &mut deferred_activations,
                            &mut mods_cfg,
                            &mut mods_cfg_dirty,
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
                                if removals_remaining == 0 {
                                    let ctx = order_ctx.get_or_insert_with(|| {
                                        let local_index = LocalModIndex::scan_for_version(
                                            paths,
                                            target_ver.as_deref(),
                                        );
                                        LoadOrderContext::build(&mods_cfg, &local_index)
                                    });
                                    if mods_cfg.insert_with_context(&info.order_hints(), ctx) {
                                        mods_cfg_dirty = true;
                                    }
                                } else {
                                    deferred_activations.push(info.order_hints());
                                }
                            }
                            let hist_item = HistoryItem {
                                workshop_id: wid,
                                package_id: pkg,
                                title: item.title.clone(),
                                action: ChangeKind::Add,
                                rolled_back: false,
                                rolled_back_at: None,
                            };
                            if is_rollback {
                                if let Some(src_bid) = &item.source_block_id {
                                    history.record_rollback(
                                        &[(src_bid.clone(), wid)],
                                        vec![hist_item.clone()],
                                    );
                                    history_dirty = true;
                                }
                            } else {
                                history.append_to_block(
                                    &run_block_id,
                                    BlockKind::Apply,
                                    hist_item.clone(),
                                );
                                history_dirty = true;
                            }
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

        drop(del_tx);
    });

    // Apply any activations still buffered (e.g., if removals finished abnormally)
    // and perform a guaranteed final flush.
    apply_deferred_activations(
        &mut order_ctx,
        &mut deferred_activations,
        &mut mods_cfg,
        &mut mods_cfg_dirty,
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

    on_progress(SyncProgress {
        fraction: 0.96,
        label: "Flushing Steam callbacks…".into(),
    });
    drop(session);

    on_progress(SyncProgress {
        fraction: 1.0,
        label: if failed.is_empty() {
            "Done!".into()
        } else {
            format!("Completed with {} failure(s)", failed.len())
        },
    });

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
pub fn execute_permanent_delete<F>(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    targets: &[DeleteTarget],
    mut on_progress: F,
) -> Result<SyncOutcome>
where
    F: FnMut(SyncProgress),
{
    if targets.is_empty() {
        return Ok(SyncOutcome {
            succeeded: Vec::new(),
            failed: HashMap::new(),
            backup_path: None,
            updated_mods: Vec::new(),
            already_current_updates: Vec::new(),
            failed_updates: Vec::new(),
        });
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

    let total = targets.len();
    on_progress(SyncProgress {
        fraction: 0.05,
        label: "Preparing permanent deletion…".into(),
    });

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

    // 1 & 2. Run local folder deletions AND Workshop unsubscribes + folder deletions
    // concurrently in a scoped worker pool, flushing history once after deletions settle.
    let ws_results: Arc<Mutex<Vec<(u64, Result<()>)>>> = Arc::new(Mutex::new(Vec::new()));
    let local_err_bag: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let local_weight = local_targets.len() as f32 / total as f32;
    let ws_weight = ws_batch.len() as f32 / total as f32;

    std::thread::scope(|scope| {
        enum DeleteTask {
            Local {
                title: String,
                folder_path: PathBuf,
            },
            Workshop {
                wid: u64,
                mod_dir: PathBuf,
            },
        }

        let (del_tx, del_rx) = mpsc::channel::<DeleteTask>();
        let del_rx = Arc::new(Mutex::new(del_rx));
        let worker_count = targets.len().min(DELETE_POOL_THREADS);
        let canonical_local_parent = std::fs::canonicalize(&paths.local_mods_dir).ok();
        for _ in 0..worker_count {
            let rx = Arc::clone(&del_rx);
            let ws_results = Arc::clone(&ws_results);
            let local_err_bag = Arc::clone(&local_err_bag);
            let parent = canonical_local_parent.clone();
            scope.spawn(move || {
                loop {
                    let task = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    let Ok(task) = task else {
                        break;
                    };
                    match task {
                        DeleteTask::Local { title, folder_path } => {
                            let canonical_target = std::fs::canonicalize(&folder_path).ok();
                            match (&parent, canonical_target) {
                                (Some(p), Some(dir)) if dir.starts_with(p) && dir != *p => {
                                    if let Err(e) = std::fs::remove_dir_all(&dir) {
                                        local_err_bag
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .push(format!("{title}: {e}"));
                                    }
                                }
                                _ => {
                                    local_err_bag
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .push(format!(
                                            "{title}: refused to delete path outside RimWorld/Mods"
                                        ));
                                }
                            }
                        }
                        DeleteTask::Workshop { wid, mod_dir } => {
                            let disk_res = if mod_dir.exists() {
                                std::fs::remove_dir_all(&mod_dir).with_context(|| {
                                    format!("failed deleting {}", mod_dir.display())
                                })
                            } else {
                                Ok(())
                            };
                            ws_results
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((wid, disk_res));
                        }
                    }
                }
            });
        }

        // Queue all local deletes right away so they run alongside Steam unsubscribes.
        if !local_targets.is_empty() {
            on_progress(SyncProgress {
                fraction: 0.08,
                label: format!("Deleting {} local mod folder(s)…", local_targets.len()),
            });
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
            let ws_base = 0.08 + local_weight * 0.84;
            sess.uninstall_batch(
                &ws_batch,
                &paths.workshop_content_dir,
                Duration::from_secs(45),
                |batch_frac, label| {
                    let frac = (ws_base + batch_frac * ws_weight * 0.84).clamp(0.08, 0.92);
                    on_progress(SyncProgress { fraction: frac, label });
                },
                |wid, unsub| match unsub {
                    Ok(()) => {
                        let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                        let _ = del_tx.send(DeleteTask::Workshop { wid, mod_dir });
                    }
                    Err(e) => {
                        failed.insert(wid, e.to_string());
                    }
                },
            );
        }

        drop(del_tx);
    });

    local_errors.extend(
        local_err_bag
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..),
    );
    let mut history_dirty = false;
    for (wid, disk_res) in ws_results.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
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
                history_dirty = true;
                deleted_workshop.push(hist_item);
            }
            Err(e) => {
                failed.insert(wid, e.to_string());
            }
        }
    }
    if history_dirty && let Err(e) = history.save(dirs) {
        fatal_io_error = Some(e);
    }

    if let Some(err) = fatal_io_error {
        return Err(err);
    }

    drop(session);

    if !local_errors.is_empty() && deleted_workshop.is_empty() && failed.is_empty() {
        bail!("{}", local_errors.join("; "));
    }

    on_progress(SyncProgress {
        fraction: 1.0,
        label: if failed.is_empty() {
            "Done!".into()
        } else {
            format!("Completed with {} failure(s)", failed.len())
        },
    });

    Ok(SyncOutcome {
        succeeded: deleted_workshop,
        failed,
        backup_path: None,
        updated_mods: Vec::new(),
        already_current_updates: Vec::new(),
        failed_updates: Vec::new(),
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
