use super::{
    SyncActionItem, SyncOutcome, build_order_context_from_index, record_sync_history,
    shared_removal_package_ids, spawn_scoped_pool, sync_batch_secs,
};
use crate::core::state_store::{ChangeKind, HistoryItem, HistoryStore};
use crate::model::ids::{PackageId, PackageSet};
use crate::model::progress::{
    self, BATCH, BatchEstimate, STEAM_OPEN, SYNC_FINISH, SYNC_PREPARE, Tracker,
};
use crate::platform::paths::{AppDirs, ResolvedPaths};
use crate::platform::process::RuntimeGuardStatus;
use crate::rimworld::local_mods::{
    LocalModIndex, ModSource, parse_mod_folder, parse_mod_folder_for_version,
};
use crate::rimworld::mods_config::{LoadOrderContext, ModOrderHints, ModsConfig};
use crate::steam::ugc::{
    DEFAULT_INSTALL_TIMEOUT, DEFAULT_UNINSTALL_TIMEOUT, DEFAULT_UPDATE_TIMEOUT, SteamUgcSession,
    SyncBatchEvent, SyncBatchSpec, classify_ugc_error,
};
use crate::steam::updates::{FailedUpdate, UpdateOutcome};
use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use uuid::Uuid;

/// Inputs for [`execute_sync`].
pub struct SyncRequest<'a> {
    pub paths: &'a ResolvedPaths,
    pub dirs: &'a AppDirs,
    pub items: &'a [SyncActionItem],
    pub extra_updates: &'a [(u64, String)],
    pub update_web_times: &'a HashMap<u64, i64>,
    pub update_web_ok: bool,
    pub is_rollback: bool,
    pub estimate: BatchEstimate,
}

struct SyncRunState<'a> {
    paths: &'a ResolvedPaths,
    dirs: &'a AppDirs,
    is_rollback: bool,
    run_block_id: String,
    target_ver: Option<String>,
    pre_sync_index: LocalModIndex,
    removal_pkg_ids: HashMap<u64, PackageId>,
    shared_pkg_ids: PackageSet,
    remove_by_wid: HashMap<u64, &'a SyncActionItem>,
    add_by_wid: HashMap<u64, &'a SyncActionItem>,
    update_titles: HashMap<u64, String>,
    update_web_times: &'a HashMap<u64, i64>,
    has_activations: bool,
    removals_remaining: usize,
    removed_wids: HashSet<u64>,
    order_ctx: Option<LoadOrderContext>,
    deferred_activations: Vec<ModOrderHints>,
    mods_cfg: ModsConfig,
    history: HistoryStore,
    mods_cfg_dirty: bool,
    history_dirty: bool,
    backup_path: Option<String>,
    dirs_to_cleanup: Vec<PathBuf>,
    succeeded_history: Vec<HistoryItem>,
    failed: HashMap<u64, String>,
    mod_updates: UpdateOutcome,
    fatal_io_error: Option<anyhow::Error>,
}

impl<'a> SyncRunState<'a> {
    fn flush_pending_state(&mut self) -> Result<()> {
        if self.mods_cfg_dirty {
            if self.backup_path.is_none() {
                self.backup_path = self
                    .mods_cfg
                    .save_with_backup(&self.paths.mods_config_path, &self.dirs.backups_dir)?
                    .map(|p| p.display().to_string());
            } else {
                self.mods_cfg.save_without_backup(&self.paths.mods_config_path)?;
            }
            self.mods_cfg_dirty = false;
        }
        if self.history_dirty {
            self.history.save(self.dirs)?;
            self.history_dirty = false;
        }
        Ok(())
    }

    fn apply_activations(&mut self) {
        if !self.has_activations || self.deferred_activations.is_empty() {
            return;
        }
        let ctx = self.order_ctx.get_or_insert_with(|| {
            build_order_context_from_index(&self.pre_sync_index, &self.mods_cfg, &self.removed_wids)
        });
        for hints in self.deferred_activations.drain(..) {
            if self.mods_cfg.insert_with_context(&hints, ctx) {
                self.mods_cfg_dirty = true;
            }
        }
    }

    fn handle_event(&mut self, ev: SyncBatchEvent) {
        match ev {
            SyncBatchEvent::RemovalDone(wid, res) => self.on_removal_done(wid, res),
            SyncBatchEvent::InstallDone(wid, res) => self.on_install_done(wid, res),
            SyncBatchEvent::UpdateDone(wid, res) => {
                let title = self
                    .update_titles
                    .get(&wid)
                    .cloned()
                    .unwrap_or_else(|| wid.to_string());
                match res {
                    Ok(true) => self.mod_updates.updated.push((wid, title)),
                    Ok(false) => {
                        let ts = self.update_web_times.get(&wid).copied().unwrap_or(0);
                        self.mod_updates.already_current.push((wid, ts));
                    }
                    Err(e) => self.mod_updates.failed.push(FailedUpdate {
                        workshop_id: wid,
                        title,
                        kind: classify_ugc_error(&e),
                        reason: format!("{e:#}"),
                    }),
                }
            }
            SyncBatchEvent::TickFlush => {
                if self.fatal_io_error.is_none()
                    && let Err(e) = self.flush_pending_state()
                {
                    self.fatal_io_error = Some(e);
                }
            }
        }
    }

    fn on_removal_done(&mut self, wid: u64, res: Result<()>) {
        self.removals_remaining = self.removals_remaining.saturating_sub(1);
        let Some(&item) = self.remove_by_wid.get(&wid) else {
            return;
        };
        match res {
            Ok(()) => {
                self.removed_wids.insert(wid);
                self.dirs_to_cleanup
                    .push(self.paths.workshop_content_dir.join(wid.to_string()));
                let pkg = self.removal_pkg_ids.get(&wid).cloned();
                if let Some(pkg_id) = &pkg
                    && !self.shared_pkg_ids.contains(pkg_id)
                    && self.mods_cfg.remove_package(pkg_id).unwrap_or(false)
                {
                    self.mods_cfg_dirty = true;
                }
                let (hist_item, dirty) = record_sync_history(
                    &mut self.history,
                    self.is_rollback,
                    &self.run_block_id,
                    item,
                    pkg,
                    ChangeKind::Remove,
                );
                self.history_dirty |= dirty;
                self.succeeded_history.push(hist_item);
            }
            Err(e) => {
                self.failed.insert(wid, e.to_string());
            }
        }
        if self.removals_remaining == 0 {
            self.apply_activations();
        }
    }

    fn on_install_done(&mut self, wid: u64, res: Result<()>) {
        let Some(&item) = self.add_by_wid.get(&wid) else {
            return;
        };
        match res {
            Ok(()) => {
                let mod_dir = self.paths.workshop_content_dir.join(wid.to_string());
                let parsed = parse_mod_folder_for_version(
                    &mod_dir,
                    ModSource::Workshop,
                    Some(wid),
                    self.target_ver.as_deref(),
                );
                let pkg = parsed.as_ref().map(|p| p.package_id.clone());
                if item.activate_on_add
                    && let Some(info) = &parsed
                {
                    self.deferred_activations.push(info.order_hints());
                    if self.removals_remaining == 0 {
                        self.apply_activations();
                    }
                }
                let (hist_item, dirty) = record_sync_history(
                    &mut self.history,
                    self.is_rollback,
                    &self.run_block_id,
                    item,
                    pkg,
                    ChangeKind::Add,
                );
                self.history_dirty |= dirty;
                self.succeeded_history.push(hist_item);
            }
            Err(e) => {
                self.failed.insert(wid, e.to_string());
            }
        }
    }
}

fn cleanup_removed_dirs(dirs: Vec<PathBuf>) {
    if dirs.is_empty() {
        return;
    }
    std::thread::scope(|scope| {
        let del_tx = spawn_scoped_pool(scope, dirs.len(), |dir: PathBuf| {
            if dir.exists()
                && let Err(e) = std::fs::remove_dir_all(&dir)
            {
                tracing::warn!("failed cleaning unsubscribed mod folder {}: {e}", dir.display());
            }
        });
        for dir in dirs {
            let _ = del_tx.send(dir);
        }
        drop(del_tx);
    });
}

struct PartitionedItems<'a> {
    removal_pkg_ids: HashMap<u64, PackageId>,
    remove_by_wid: HashMap<u64, &'a SyncActionItem>,
    add_by_wid: HashMap<u64, &'a SyncActionItem>,
    remove_batch: Vec<(u64, String)>,
    add_batch: Vec<(u64, String)>,
    touched_wids: HashSet<u64>,
}

fn partition_sync_items<'a>(paths: &ResolvedPaths, items: &'a [SyncActionItem]) -> PartitionedItems<'a> {
    let mut out = PartitionedItems {
        removal_pkg_ids: HashMap::new(),
        remove_by_wid: HashMap::new(),
        add_by_wid: HashMap::new(),
        remove_batch: Vec::new(),
        add_batch: Vec::new(),
        touched_wids: HashSet::new(),
    };
    for item in items {
        out.touched_wids.insert(item.workshop_id);
        match item.action {
            ChangeKind::Remove => {
                let mod_dir = paths.workshop_content_dir.join(item.workshop_id.to_string());
                if let Some(info) =
                    parse_mod_folder(&mod_dir, ModSource::Workshop, Some(item.workshop_id))
                {
                    out.removal_pkg_ids.insert(item.workshop_id, info.package_id);
                }
                out.remove_by_wid.insert(item.workshop_id, item);
                out.remove_batch.push((item.workshop_id, item.title.clone()));
            }
            ChangeKind::Add => {
                out.add_by_wid.insert(item.workshop_id, item);
                out.add_batch.push((item.workshop_id, item.title.clone()));
            }
        }
    }
    out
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
/// `tracker` holds the stages from [`super::sync_stages`]; `req.estimate` weights the batch.
pub fn execute_sync(req: SyncRequest<'_>, tracker: &mut Tracker) -> Result<SyncOutcome> {
    let SyncRequest {
        paths,
        dirs,
        items,
        extra_updates,
        update_web_times,
        update_web_ok,
        is_rollback,
        estimate,
    } = req;
    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_sync() {
        bail!("{reason}");
    }
    if items.is_empty() {
        return Ok(SyncOutcome::default());
    }

    tracker.enter(SYNC_PREPARE, "Connecting to Steam…");
    let part = partition_sync_items(paths, items);

    let mods_cfg = ModsConfig::load(&paths.mods_config_path)?;
    let target_ver = mods_cfg.major_minor();
    let pre_sync_index = LocalModIndex::scan_for_version(paths, target_ver.as_deref());
    let shared_pkg_ids = shared_removal_package_ids(&pre_sync_index, items, &part.removal_pkg_ids);

    tracker.enter_keep_label(STEAM_OPEN);
    let session = SteamUgcSession::open(&paths.steam_api_lib_path)
        .context("could not initialize Steamworks UGC session")?;
    let history = HistoryStore::load(dirs)?;

    let update_batch: Vec<(u64, String)> = extra_updates
        .iter()
        .filter(|(wid, _)| !part.touched_wids.contains(wid))
        .cloned()
        .collect();
    let update_wids: Vec<u64> = update_batch.iter().map(|(w, _)| *w).collect();
    tracker.set_secs(BATCH, sync_batch_secs(&estimate, items, &update_wids));

    let mut state = SyncRunState {
        paths,
        dirs,
        is_rollback,
        run_block_id: Uuid::new_v4().to_string(),
        target_ver,
        pre_sync_index,
        removal_pkg_ids: part.removal_pkg_ids,
        shared_pkg_ids,
        has_activations: part.add_by_wid.values().any(|i| i.activate_on_add),
        removals_remaining: part.remove_batch.len(),
        remove_by_wid: part.remove_by_wid,
        add_by_wid: part.add_by_wid,
        update_titles: update_batch.iter().cloned().collect(),
        update_web_times,
        removed_wids: HashSet::new(),
        order_ctx: None,
        deferred_activations: Vec::new(),
        mods_cfg,
        history,
        mods_cfg_dirty: false,
        history_dirty: false,
        backup_path: None,
        dirs_to_cleanup: Vec::new(),
        succeeded_history: Vec::new(),
        failed: HashMap::new(),
        mod_updates: UpdateOutcome {
            web_ok: update_web_ok,
            opened_steamworks: true,
            ..UpdateOutcome::default()
        },
        fatal_io_error: None,
    };

    let spec = SyncBatchSpec {
        removals: &part.remove_batch,
        installs: &part.add_batch,
        updates: &update_batch,
        workshop_content_dir: Some(&paths.workshop_content_dir),
        uninstall_timeout: DEFAULT_UNINSTALL_TIMEOUT,
        install_timeout: DEFAULT_INSTALL_TIMEOUT,
        update_timeout: DEFAULT_UPDATE_TIMEOUT,
        estimate,
    };
    tracker.enter_keep_label(BATCH);
    let stats = session.sync_batch(&spec, |step, label| tracker.step(step, label), |ev| {
        state.handle_event(ev);
    });

    tracker.enter(SYNC_FINISH, "Flushing Steam callbacks…");
    state.apply_activations();
    if state.fatal_io_error.is_none()
        && let Err(e) = state.flush_pending_state()
    {
        state.fatal_io_error = Some(e);
    }

    // Always close the helper and remove already-unsubscribed folders before
    // propagating any fatal I/O error so orphaned mod directories are not left behind.
    drop(session);
    cleanup_removed_dirs(state.dirs_to_cleanup);
    if let Some(err) = state.fatal_io_error {
        return Err(err);
    }

    tracker.complete(if state.failed.is_empty() {
        "Done!".to_string()
    } else {
        format!("Completed with {} failure(s)", state.failed.len())
    });
    if state.failed.is_empty() && state.mod_updates.failed.is_empty() {
        let mut samples = tracker.measured();
        samples.extend(stats.measured(&spec.estimate));
        progress::learn(&dirs.data_dir, &samples);
    }

    Ok(SyncOutcome {
        succeeded: state.succeeded_history,
        failed: state.failed,
        backup_path: state.backup_path,
        mod_updates: state.mod_updates,
    })
}
