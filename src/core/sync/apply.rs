use super::{
    SyncActionItem, SyncOutcome, build_order_context, record_sync_history,
    shared_removal_package_ids, spawn_scoped_pool, sync_batch_secs,
};
use crate::platform::paths::{AppDirs, ResolvedPaths};
use crate::rimworld::local_mods::{ModSource, parse_mod_folder, parse_mod_folder_for_version};
use crate::rimworld::mods_config::{LoadOrderContext, ModOrderHints, ModsConfig};
use crate::platform::process::RuntimeGuardStatus;
use crate::core::progress::{self, BATCH, BatchEstimate, Progress, STEAM_OPEN, SYNC_FINISH, SYNC_PREPARE, Tracker};
use crate::core::state_store::{ChangeKind, HistoryItem, HistoryStore};
use crate::steam::ugc::{SteamUgcSession, SyncBatchEvent, SyncBatchSpec};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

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

