use super::{DeleteTarget, SyncOutcome, spawn_scoped_pool};
use crate::platform::paths::{AppDirs, ResolvedPaths};
use crate::platform::process::RuntimeGuardStatus;
use crate::core::progress::{self, BATCH, BatchEstimate, DELETE_FINISH, Progress, STEAM_OPEN, SYNC_PREPARE, Tracker};
use crate::core::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore};
use crate::steam::ugc::{SteamUgcSession, SyncBatchEvent, SyncBatchSpec};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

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

