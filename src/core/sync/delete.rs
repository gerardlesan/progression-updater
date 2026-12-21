use super::{DeleteTarget, SyncOutcome, spawn_scoped_pool};
use crate::core::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore};
use crate::model::progress::{
    self, BATCH, BatchEstimate, DELETE_FINISH, Progress, STEAM_OPEN, SYNC_PREPARE, Tracker,
};
use crate::platform::paths::{AppDirs, ResolvedPaths};
use crate::platform::process::RuntimeGuardStatus;
use crate::steam::ugc::{
    DEFAULT_INSTALL_TIMEOUT, DEFAULT_UNINSTALL_TIMEOUT, DEFAULT_UPDATE_TIMEOUT, SteamUgcSession,
    SyncBatchEvent, SyncBatchSpec,
};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

type WsDeleteResults = Arc<Mutex<Vec<(u64, Result<()>)>>>;

enum DeleteTask {
    Local { title: String, folder_path: PathBuf },
    Workshop { wid: u64, mod_dir: PathBuf },
}

struct DeleteFlushState<'a> {
    dirs: &'a AppDirs,
    delete_block_id: String,
    ws_by_wid: HashMap<u64, &'a DeleteTarget>,
    history: HistoryStore,
    deleted_workshop: Vec<HistoryItem>,
    failed: HashMap<u64, String>,
    fatal_io_error: Option<anyhow::Error>,
}

impl DeleteFlushState<'_> {
    fn drain_and_flush(&mut self, ws_results: &Mutex<Vec<(u64, Result<()>)>>) {
        let mut dirty = false;
        let finished: Vec<(u64, Result<()>)> = ws_results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for (wid, disk_res) in finished {
            let Some(target) = self.ws_by_wid.get(&wid) else {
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
                    self.history.append_to_block(
                        &self.delete_block_id,
                        BlockKind::Delete,
                        hist_item.clone(),
                    );
                    dirty = true;
                    self.deleted_workshop.push(hist_item);
                }
                Err(e) => {
                    self.failed.insert(wid, e.to_string());
                }
            }
        }
        if dirty
            && self.fatal_io_error.is_none()
            && let Err(e) = self.history.save(self.dirs)
        {
            self.fatal_io_error = Some(e);
        }
    }
}

fn run_delete_task(
    task: DeleteTask,
    canonical_local_parent: Option<&PathBuf>,
    ws_results: &WsDeleteResults,
    local_err_bag: &Arc<Mutex<Vec<String>>>,
) {
    match task {
        DeleteTask::Local { title, folder_path } => {
            let canonical_target = std::fs::canonicalize(&folder_path).ok();
            match (canonical_local_parent, canonical_target) {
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
            ws_results
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((wid, disk_res));
        }
    }
}

fn finalize_delete_outcome(
    dirs: &AppDirs,
    mut state: DeleteFlushState<'_>,
    local_errors: Vec<String>,
    tracker: &mut Tracker,
    batch_stats: progress::BatchStats,
    estimate: &BatchEstimate,
) -> Result<SyncOutcome> {
    if let Some(err) = state.fatal_io_error.take() {
        return Err(err);
    }
    if !local_errors.is_empty() && state.deleted_workshop.is_empty() && state.failed.is_empty() {
        bail!("{}", local_errors.join("; "));
    }
    tracker.complete(if state.failed.is_empty() {
        "Done!".to_string()
    } else {
        format!("Completed with {} failure(s)", state.failed.len())
    });
    if state.failed.is_empty() && local_errors.is_empty() {
        let mut samples = tracker.measured();
        samples.extend(batch_stats.measured(estimate));
        progress::learn(&dirs.data_dir, &samples);
    }
    Ok(SyncOutcome {
        succeeded: state.deleted_workshop,
        failed: state.failed,
        ..SyncOutcome::default()
    })
}

/// Permanently deletes disabled mods from disk:
/// - Workshop mods: unsubscribed via Steamworks helper, deleted from `workshop/content/294100/<id>`,
///   and recorded in `history.json` (`BlockKind::Delete`) so they can still be re-subscribed via Recent.
/// - Local mods: deleted directly from `RimWorld/Mods/` (irreversible, not recorded in Recent).
pub fn execute_permanent_delete(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    targets: &[DeleteTarget],
    emit: impl FnMut(Progress) + Send + 'static,
) -> Result<SyncOutcome> {
    if targets.is_empty() {
        return Ok(SyncOutcome::default());
    }
    let has_workshop = targets.iter().any(|t| t.workshop_id.is_some());
    let guard = RuntimeGuardStatus::probe();
    let block = if has_workshop {
        guard.block_reason_for_sync()
    } else {
        guard.block_reason_for_config()
    };
    if let Some(reason) = block {
        bail!("{reason}");
    }

    let timings = progress::timings(&dirs.data_dir);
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
            SteamUgcSession::open(&paths.steam_api_lib_path)
                .context("could not initialize Steamworks UGC session")?,
        )
    } else {
        None
    };

    let (mut ws_by_wid, mut ws_batch, mut local_targets) = (HashMap::new(), Vec::new(), Vec::new());
    for target in targets {
        if let Some(wid) = target.workshop_id {
            ws_by_wid.insert(wid, target);
            ws_batch.push((wid, target.title.clone()));
        } else {
            local_targets.push(target);
        }
    }

    let mut state = DeleteFlushState {
        dirs,
        delete_block_id: Uuid::new_v4().to_string(),
        ws_by_wid,
        history: HistoryStore::load(dirs)?,
        deleted_workshop: Vec::new(),
        failed: HashMap::new(),
        fatal_io_error: None,
    };
    let ws_results: WsDeleteResults = Arc::new(Mutex::new(Vec::new()));
    let local_err_bag: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut batch_stats = progress::BatchStats::default();

    std::thread::scope(|scope| {
        let canonical_local_parent = std::fs::canonicalize(&paths.local_mods_dir).ok();
        let ws_res_ref = Arc::clone(&ws_results);
        let local_err_ref = Arc::clone(&local_err_bag);
        let del_tx = spawn_scoped_pool(scope, targets.len(), move |task: DeleteTask| {
            run_delete_task(task, canonical_local_parent.as_ref(), &ws_res_ref, &local_err_ref);
        });

        for target in &local_targets {
            let _ = del_tx.send(DeleteTask::Local {
                title: target.title.clone(),
                folder_path: target.folder_path.clone(),
            });
        }

        if !ws_batch.is_empty()
            && let Some(sess) = session.as_ref()
        {
            let spec = SyncBatchSpec {
                removals: &ws_batch,
                installs: &[],
                updates: &[],
                workshop_content_dir: Some(&paths.workshop_content_dir),
                uninstall_timeout: DEFAULT_UNINSTALL_TIMEOUT,
                install_timeout: DEFAULT_INSTALL_TIMEOUT,
                update_timeout: DEFAULT_UPDATE_TIMEOUT,
                estimate: estimate.clone(),
            };
            tracker.enter_keep_label(BATCH);
            batch_stats = sess.sync_batch(&spec, |step, label| tracker.step(step, label), |ev| {
                match ev {
                    SyncBatchEvent::RemovalDone(wid, Ok(())) => {
                        let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                        let _ = del_tx.send(DeleteTask::Workshop { wid, mod_dir });
                    }
                    SyncBatchEvent::RemovalDone(wid, Err(e)) => {
                        state.failed.insert(wid, e.to_string());
                    }
                    SyncBatchEvent::TickFlush => state.drain_and_flush(&ws_results),
                    _ => {}
                }
            });
        }

        let finish_label = if local_targets.is_empty() || !ws_batch.is_empty() {
            "Deleting from disk…".to_string()
        } else {
            format!("Deleting {} local mod folder(s)…", local_targets.len())
        };
        tracker.enter(DELETE_FINISH, finish_label);
        drop(del_tx);
    });

    let local_errors: Vec<String> = local_err_bag
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    state.drain_and_flush(&ws_results);
    drop(session);

    finalize_delete_outcome(dirs, state, local_errors, &mut tracker, batch_stats, &estimate)
}
