use crate::config::{AppDirs, ResolvedPaths};
use crate::local_mods::{ModSource, parse_mod_folder};
use crate::mods_config::ModsConfig;
use crate::process_guard::RuntimeGuardStatus;
use crate::state_store::{ChangeKind, HistoryItem, HistoryStore};
use crate::steam_ugc::SteamUgcSession;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::time::Duration;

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

    let mut succeeded_adds: Vec<(u64, String, bool)> = Vec::new();
    let mut succeeded_removes: Vec<(u64, String, Option<String>)> = Vec::new();
    let mut failed: HashMap<u64, String> = HashMap::new();

    for (idx, item) in items.iter().enumerate() {
        let base_frac = idx as f32 / total as f32;
        let span = 0.88 / total as f32;

        match item.action {
            ChangeKind::Add => {
                on_progress(SyncProgress {
                    fraction: (0.05 + base_frac * 0.88).clamp(0.05, 0.93),
                    label: format!("Subscribing {}/{}: {}", idx + 1, total, item.title),
                });

                session.subscribe_sequential(item.workshop_id);
                let _ = session.trigger_download(item.workshop_id);

                let res = session.wait_for_install(
                    item.workshop_id,
                    &paths.workshop_content_dir,
                    Duration::from_secs(180),
                    |item_frac, bytes| {
                        let detail = if let Some((got, tot)) = bytes {
                            format!(
                                "Downloading {}/{}: {} ({:.1}/{:.1} MB)",
                                idx + 1,
                                total,
                                item.title,
                                got as f64 / (1024.0 * 1024.0),
                                tot as f64 / (1024.0 * 1024.0)
                            )
                        } else {
                            format!("Installing {}/{}: {}", idx + 1, total, item.title)
                        };
                        on_progress(SyncProgress {
                            fraction: (0.05 + base_frac * 0.88 + item_frac * span)
                                .clamp(0.05, 0.93),
                            label: detail,
                        });
                    },
                );

                match res {
                    Ok(()) => succeeded_adds.push((
                        item.workshop_id,
                        item.title.clone(),
                        item.activate_on_add,
                    )),
                    Err(e) => {
                        failed.insert(item.workshop_id, e.to_string());
                    }
                }
            }
            ChangeKind::Remove => {
                on_progress(SyncProgress {
                    fraction: (0.05 + base_frac * 0.88).clamp(0.05, 0.93),
                    label: format!("Removing {}/{}: {}", idx + 1, total, item.title),
                });

                session.unsubscribe_sequential(item.workshop_id);
                let res = session.wait_for_uninstall(
                    item.workshop_id,
                    &paths.workshop_content_dir,
                    Duration::from_secs(45),
                );
                match res {
                    Ok(()) => {
                        let pkg = removal_pkg_ids.get(&item.workshop_id).cloned();
                        succeeded_removes.push((item.workshop_id, item.title.clone(), pkg));
                    }
                    Err(e) => {
                        failed.insert(item.workshop_id, e.to_string());
                    }
                }
            }
        }
    }

    // Explicitly shut down Steam session (includes 3s tail pump) before updating ModsConfig.xml
    drop(session);

    on_progress(SyncProgress {
        fraction: 0.95,
        label: "Updating ModsConfig.xml & saving history…".into(),
    });

    let mut succeeded_history: Vec<HistoryItem> = Vec::new();
    let mut backup_path: Option<String> = None;

    if !succeeded_adds.is_empty() || !succeeded_removes.is_empty() {
        let mut mods_cfg_dirty = false;
        let mut mods_cfg = ModsConfig::load(&paths.mods_config_path)?;

        for (wid, title, pkg_opt) in &succeeded_removes {
            if let Some(pkg) = pkg_opt {
                if mods_cfg.remove_package(pkg).unwrap_or(false) {
                    mods_cfg_dirty = true;
                }
            }
            succeeded_history.push(HistoryItem {
                workshop_id: *wid,
                package_id: pkg_opt.clone(),
                title: title.clone(),
                action: ChangeKind::Remove,
                rolled_back: false,
                rolled_back_at: None,
            });
        }

        for (wid, title, activate) in &succeeded_adds {
            let mod_dir = paths.workshop_content_dir.join(wid.to_string());
            let parsed = parse_mod_folder(&mod_dir, ModSource::Workshop, Some(*wid));
            let pkg = parsed.as_ref().map(|p| p.package_id.clone());
            if *activate
                && let Some(info) = &parsed
                && mods_cfg.insert_with_anchors(&info.order_hints())
            {
                mods_cfg_dirty = true;
            }
            succeeded_history.push(HistoryItem {
                workshop_id: *wid,
                package_id: pkg,
                title: title.clone(),
                action: ChangeKind::Add,
                rolled_back: false,
                rolled_back_at: None,
            });
        }

        if mods_cfg_dirty {
            backup_path = mods_cfg
                .save_with_backup(&paths.mods_config_path)?
                .map(|p| p.display().to_string());
        }

        let mut history = HistoryStore::load(dirs).unwrap_or_default();
        if is_rollback {
            let sources: Vec<(String, u64)> = items
                .iter()
                .filter_map(|i| i.source_block_id.as_ref().map(|b| (b.clone(), i.workshop_id)))
                .collect();
            history.record_rollback(&sources, succeeded_history.clone());
        } else {
            history.record_apply(succeeded_history.clone());
        }
        history.save(dirs)?;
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
    let mut failed: HashMap<u64, String> = HashMap::new();
    let mut local_errors: Vec<String> = Vec::new();

    for (idx, target) in targets.iter().enumerate() {
        let frac = (0.08 + (idx as f32 / total as f32) * 0.84).clamp(0.08, 0.92);
        on_progress(SyncProgress {
            fraction: frac,
            label: format!("Deleting {}/{}: {}", idx + 1, total, target.title),
        });

        if let Some(wid) = target.workshop_id {
            let sess = session.as_ref().expect("Steam session opened for workshop targets");
            sess.unsubscribe_sequential(wid);
            let unsub = sess.wait_for_uninstall(
                wid,
                &paths.workshop_content_dir,
                Duration::from_secs(45),
            );
            let mod_dir = paths.workshop_content_dir.join(wid.to_string());
            let disk_res = if mod_dir.exists() {
                std::fs::remove_dir_all(&mod_dir)
                    .with_context(|| format!("failed deleting {}", mod_dir.display()))
            } else {
                Ok(())
            };
            match (unsub, disk_res) {
                (Ok(()), Ok(())) => {
                    deleted_workshop.push(HistoryItem {
                        workshop_id: wid,
                        package_id: Some(target.package_id.clone()),
                        title: target.title.clone(),
                        action: ChangeKind::Remove,
                        rolled_back: false,
                        rolled_back_at: None,
                    });
                }
                (Err(e), _) | (_, Err(e)) => {
                    failed.insert(wid, e.to_string());
                }
            }
        } else {
            // Local mod: safety-check that folder is strictly inside local_mods_dir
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
    }

    drop(session);

    if !deleted_workshop.is_empty() {
        let mut history = HistoryStore::load(dirs).unwrap_or_default();
        history.record_delete(deleted_workshop.clone());
        history.save(dirs)?;
    }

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
pub fn disable_mods_in_config(paths: &ResolvedPaths, package_ids: &[String]) -> Result<()> {
    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_config() {
        bail!("{reason}");
    }
    let mut cfg = ModsConfig::load(&paths.mods_config_path)?;
    for package_id in package_ids {
        cfg.remove_package(package_id)?;
    }
    cfg.save_with_backup(&paths.mods_config_path)?;
    Ok(())
}

/// Re-enables disabled on-disk mods into `ModsConfig.xml` in one write, using loadAfter/loadBefore anchors.
pub fn reenable_mods_in_config(
    paths: &ResolvedPaths,
    hints: &[crate::mods_config::ModOrderHints],
) -> Result<()> {
    let guard = RuntimeGuardStatus::probe();
    if let Some(reason) = guard.block_reason_for_config() {
        bail!("{reason}");
    }
    let mut cfg = ModsConfig::load(&paths.mods_config_path)?;
    for hint in hints {
        cfg.insert_with_anchors(hint);
    }
    cfg.save_with_backup(&paths.mods_config_path)?;
    Ok(())
}
