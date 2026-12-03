use crate::config::{AppDirs, ResolvedPaths};
use crate::local_mods::{
    LocalModIndex, ModSource, parse_mod_folder, parse_mod_folder_for_version,
};
use crate::mods_config::{LoadOrderContext, ModsConfig};
use crate::process_guard::RuntimeGuardStatus;
use crate::state_store::{BlockKind, ChangeKind, HistoryItem, HistoryStore};
use crate::steam_ugc::SteamUgcSession;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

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
}

/// Runs Apply or Rollback atomically per mod:
/// 1. Checks process guards (Steam running, RimWorld & RimSort closed).
/// 2. Reads `About.xml` for every Removal *before* unsubscribing so we know its `packageId`.
/// 3. Opens `libsteam_api.so`, executes sequential Subscribe / Unsubscribe calls with callback pumping
///    and disk/download progress polling.
/// 4. Commits ONLY the succeeded items into `ModsConfig.xml` (with backup + `loadAfter`/`loadBefore` anchor insertion)
///    and records an Update Block in `history.json`.
pub fn execute_sync<F>(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    items: &[SyncActionItem],
    is_rollback: bool,
    mut on_progress: F,
) -> Result<SyncOutcome>
where
    F: FnMut(SyncProgress),
{
    if items.is_empty() {
        return Ok(SyncOutcome {
            succeeded: Vec::new(),
            failed: HashMap::new(),
            backup_path: None,
        });
    }

    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_sync() {
        bail!("{reason}");
    }

    let total = items.len();
    on_progress(SyncProgress {
        fraction: 0.02,
        label: "Reading mod metadata & initializing Steam…".into(),
    });

    // Read removed mods' About.xml before unsubscribing, since Steam deletes the folder.
    let mut removal_pkg_ids: HashMap<u64, String> = HashMap::new();
    for item in items {
        if item.action == ChangeKind::Remove {
            let mod_dir = paths.workshop_content_dir.join(item.workshop_id.to_string());
            if let Some(info) = parse_mod_folder(&mod_dir, ModSource::Workshop, Some(item.workshop_id)) {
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
    let mut fatal_io_error: Option<anyhow::Error> = None;

    // Helper: commit ModsConfig.xml atomically, taking a backup once before the first write.
    let mut save_mods_cfg = |cfg: &ModsConfig| -> Result<()> {
        if backup_path.is_none() {
            backup_path = cfg
                .save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?
                .map(|p| p.display().to_string());
        } else {
            cfg.save_without_backup(&paths.mods_config_path)?;
        }
        Ok(())
    };

    let mut remove_by_wid: HashMap<u64, &SyncActionItem> = HashMap::new();
    let mut remove_batch: Vec<(u64, String)> = Vec::new();
    let mut add_by_wid: HashMap<u64, &SyncActionItem> = HashMap::new();
    let mut add_batch: Vec<(u64, String)> = Vec::new();

    for item in items {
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

    let remove_weight = remove_batch.len() as f32 / total as f32;
    let add_weight = add_batch.len() as f32 / total as f32;

    // 1. Run all removals first (pipelined) so removed mods are cleared from disk and
    //    ModsConfig.xml before computing LoadOrderContext for newly added mods.
    if !remove_batch.is_empty() {
        session.uninstall_batch(
            &remove_batch,
            &paths.workshop_content_dir,
            Duration::from_secs(45),
            |batch_frac, label| {
                let frac = (0.05 + batch_frac * remove_weight * 0.88).clamp(0.05, 0.93);
                on_progress(SyncProgress { fraction: frac, label });
            },
            |wid, res| {
                let Some(item) = remove_by_wid.get(&wid) else {
                    return;
                };
                match res {
                    Ok(()) => {
                        let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                        if mod_dir.exists() {
                            let _ = std::fs::remove_dir_all(&mod_dir);
                        }
                        let pkg = removal_pkg_ids.get(&wid).cloned();
                        if let Some(pkg_id) = &pkg
                            && mods_cfg.remove_package(pkg_id).unwrap_or(false)
                            && let Err(e) = save_mods_cfg(&mods_cfg)
                        {
                            fatal_io_error = Some(e);
                            return;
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
                            }
                        } else {
                            history.append_to_block(
                                &run_block_id,
                                BlockKind::Apply,
                                hist_item.clone(),
                            );
                        }
                        if let Err(e) = history.save(dirs) {
                            fatal_io_error = Some(e);
                            return;
                        }
                        succeeded_history.push(hist_item);
                    }
                    Err(e) => {
                        failed.insert(wid, e.to_string());
                    }
                }
            },
        );
    }

    if let Some(err) = fatal_io_error {
        return Err(err);
    }

    // 2. Run all additions pipelined: subscribe sequentially (~1s apart) while Steam
    //    downloads all queued mods in parallel, committing each mod as soon as it lands.
    if !add_batch.is_empty() {
        let has_activations = add_by_wid.values().any(|i| i.activate_on_add);
        let mut order_ctx = if has_activations {
            let local_index = LocalModIndex::scan_for_version(paths, target_ver.as_deref());
            LoadOrderContext::build(&mods_cfg, &local_index)
        } else {
            LoadOrderContext::default()
        };

        let add_base = 0.05 + remove_weight * 0.88;
        session.install_batch(
            &add_batch,
            &paths.workshop_content_dir,
            Duration::from_secs(180),
            |batch_frac, label| {
                let frac = (add_base + batch_frac * add_weight * 0.88).clamp(0.05, 0.93);
                on_progress(SyncProgress { fraction: frac, label });
            },
            |wid, res| {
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
                            && mods_cfg.insert_with_context(&info.order_hints(), &mut order_ctx)
                            && let Err(e) = save_mods_cfg(&mods_cfg)
                        {
                            fatal_io_error = Some(e);
                            return;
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
                            }
                        } else {
                            history.append_to_block(
                                &run_block_id,
                                BlockKind::Apply,
                                hist_item.clone(),
                            );
                        }
                        if let Err(e) = history.save(dirs) {
                            fatal_io_error = Some(e);
                            return;
                        }
                        succeeded_history.push(hist_item);
                    }
                    Err(e) => {
                        failed.insert(wid, e.to_string());
                    }
                }
            },
        );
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

    // 1. Delete local folders immediately (strictly validated inside local_mods_dir).
    let local_weight = local_targets.len() as f32 / total as f32;
    let ws_weight = ws_batch.len() as f32 / total as f32;
    for (idx, target) in local_targets.iter().enumerate() {
        let frac = (0.08 + ((idx as f32 / local_targets.len().max(1) as f32) * local_weight) * 0.84)
            .clamp(0.08, 0.92);
        on_progress(SyncProgress {
            fraction: frac,
            label: format!("Deleting local {}/{}: {}", idx + 1, total, target.title),
        });
        let canonical_parent = std::fs::canonicalize(&paths.local_mods_dir).ok();
        let canonical_target = std::fs::canonicalize(&target.folder_path).ok();
        match (canonical_parent, canonical_target) {
            (Some(parent), Some(dir)) if dir.starts_with(&parent) && dir != parent => {
                if let Err(e) = std::fs::remove_dir_all(&dir) {
                    local_errors.push(format!("{}: {e}", target.title));
                }
            }
            _ => {
                local_errors.push(format!(
                    "{}: refused to delete path outside RimWorld/Mods",
                    target.title
                ));
            }
        }
    }

    // 2. Unsubscribe and delete Workshop mods pipelined in one batch.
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
            |wid, unsub| {
                let Some(target) = ws_by_wid.get(&wid) else {
                    return;
                };
                let mod_dir = paths.workshop_content_dir.join(wid.to_string());
                let disk_res = if mod_dir.exists() {
                    std::fs::remove_dir_all(&mod_dir)
                        .with_context(|| format!("failed deleting {}", mod_dir.display()))
                } else {
                    Ok(())
                };
                match (unsub, disk_res) {
                    (Ok(()), Ok(())) => {
                        let hist_item = HistoryItem {
                            workshop_id: wid,
                            package_id: Some(target.package_id.clone()),
                            title: target.title.clone(),
                            action: ChangeKind::Remove,
                            rolled_back: false,
                            rolled_back_at: None,
                        };
                        history.append_to_block(
                            &delete_block_id,
                            BlockKind::Delete,
                            hist_item.clone(),
                        );
                        if let Err(e) = history.save(dirs) {
                            fatal_io_error = Some(e);
                            return;
                        }
                        deleted_workshop.push(hist_item);
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        failed.insert(wid, e.to_string());
                    }
                }
            },
        );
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
