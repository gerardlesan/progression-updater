use super::*;

pub(super) fn dispatch_rpc_window(
    ops: &impl UgcOps,
    pending_removals: &mut [PendingRemoval],
    pending_installs: &mut [PendingInstall],
    utils_available: bool,
    next_fallback_dispatch: &mut Instant,
    now: Instant,
) {
    let in_flight = pending_removals
        .iter()
        .filter(|r| matches!(r.phase, RemovalPhase::Unsubscribing { .. }))
        .count()
        + pending_installs
            .iter()
            .filter(|i| matches!(i.phase, InstallPhase::Subscribing { .. }))
            .count();

    let can_dispatch = if utils_available {
        in_flight < MAX_IN_FLIGHT_RPC
    } else {
        now >= *next_fallback_dispatch && in_flight == 0
    };
    if !can_dispatch {
        return;
    }

    let budget = if utils_available {
        MAX_IN_FLIGHT_RPC - in_flight
    } else {
        FALLBACK_DISPATCH_CHUNK
    };
    let ready_rem: Vec<usize> = pending_removals
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| match r.phase {
            RemovalPhase::Queued { ready_at, .. } if ready_at <= now => Some(idx),
            _ => None,
        })
        .collect();
    let ready_ins: Vec<usize> = pending_installs
        .iter()
        .enumerate()
        .filter_map(|(idx, i)| match i.phase {
            InstallPhase::Queued { ready_at, .. } if ready_at <= now => Some(idx),
            _ => None,
        })
        .collect();

    // Interleave removals and installs so both start on tick 0.
    let (mut rem_indices, mut ins_indices) = (Vec::new(), Vec::new());
    let (mut ri, mut ii) = (0, 0);
    while rem_indices.len() + ins_indices.len() < budget
        && (ri < ready_rem.len() || ii < ready_ins.len())
    {
        if ri < ready_rem.len() {
            rem_indices.push(ready_rem[ri]);
            ri += 1;
        }
        if rem_indices.len() + ins_indices.len() < budget && ii < ready_ins.len() {
            ins_indices.push(ready_ins[ii]);
            ii += 1;
        }
    }

    if !rem_indices.is_empty() {
        let wids: Vec<u64> = rem_indices
            .iter()
            .map(|&i| pending_removals[i].workshop_id)
            .collect();
        let handles = ops.unsubscribe_many(&wids);
        for (idx, handle) in rem_indices.into_iter().zip(handles) {
            let item = &mut pending_removals[idx];
            item.dispatched_at.get_or_insert(now);
            let prev_attempts = match item.phase {
                RemovalPhase::Queued { attempts, .. } => attempts,
                _ => 0,
            };
            // A single `handle == 0` only skips RPC tracking for that item without
            // poisoning `utils_available` for the rest of the batch.
            item.phase = if utils_available && handle != 0 {
                RemovalPhase::Unsubscribing {
                    handle,
                    sent_at: now,
                    attempts: prev_attempts + 1,
                }
            } else {
                RemovalPhase::Settling {
                    started_at: now,
                    unsubscribed_since: None,
                    rpc_confirmed: false,
                    fail_if_subscribed: None,
                }
            };
        }
        if !utils_available {
            *next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
        }
    }

    if !ins_indices.is_empty() {
        let wids: Vec<u64> = ins_indices
            .iter()
            .map(|&i| pending_installs[i].workshop_id)
            .collect();
        let handles = ops.subscribe_many(&wids);
        let mut fallback_dl = Vec::new();
        for (idx, handle) in ins_indices.into_iter().zip(handles) {
            let item = &mut pending_installs[idx];
            let prev_attempts = match item.phase {
                InstallPhase::Queued { attempts, .. } => attempts,
                _ => 0,
            };
            if utils_available && handle != 0 {
                item.phase = InstallPhase::Subscribing {
                    handle,
                    sent_at: now,
                    attempts: prev_attempts + 1,
                };
            } else {
                fallback_dl.push(item.workshop_id);
                item.phase = InstallPhase::Downloading {
                    queued_at: now,
                    last_progress_at: now,
                    last_trigger_at: now,
                    last_bytes: 0,
                    was_downloading: false,
                };
            }
        }
        if !fallback_dl.is_empty() {
            ops.trigger_downloads(&fallback_dl);
            if !utils_available {
                *next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
            }
        }
    }
}

pub(super) fn format_batch_label(
    done_plus: usize,
    total: usize,
    remaining: usize,
    active_downloads: usize,
    spotlight_dl: Option<(bool, String, u64, u64)>,
    pending_removals: &[PendingRemoval],
    pending_installs: &[PendingInstall],
    pending_updates: &[PendingUpdate],
) -> String {
    if let Some((is_update, title, got, tot)) = spotlight_dl {
        let verb = if is_update { "Updating" } else { "Downloading" };
        let extra = if active_downloads > 1 {
            format!(" (+{} active)", active_downloads - 1)
        } else {
            queued_suffix(remaining)
        };
        return format!(
            "{verb} {done_plus}/{total}: {title} ({:.1}/{:.1} MB){extra}",
            got as f64 / (1024.0 * 1024.0),
            tot as f64 / (1024.0 * 1024.0)
        );
    }
    let active_kinds = usize::from(!pending_removals.is_empty())
        + usize::from(!pending_installs.is_empty())
        + usize::from(!pending_updates.is_empty());
    if active_kinds > 1 {
        let mut parts = Vec::new();
        if !pending_removals.is_empty() {
            parts.push(format!("{} removing", pending_removals.len()));
        }
        if !pending_installs.is_empty() {
            parts.push(format!("{} installing", pending_installs.len()));
        }
        if !pending_updates.is_empty() {
            parts.push(format!("{} updating", pending_updates.len()));
        }
        format!("Syncing {done_plus}/{total}: {}", parts.join(", "))
    } else if let Some(first) = pending_removals.first() {
        format!(
            "Removing {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_removals.len())
        )
    } else if let Some(first) = pending_installs.first() {
        format!(
            "Installing {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_installs.len())
        )
    } else if let Some(first) = pending_updates.first() {
        format!(
            "Updating {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_updates.len())
        )
    } else {
        format!("Completed {total}/{total}")
    }
}

/// Polls every in-flight Subscribe/Unsubscribe `SteamAPICall_t` in one batched
/// helper call, transitions completed items, triggers newly subscribed downloads,
/// and returns permanently failed install `(workshop_id, eresult)` pairs.
pub(super) fn poll_in_flight_rpcs(
    ops: &impl UgcOps,
    pending_removals: &mut [PendingRemoval],
    pending_installs: &mut Vec<PendingInstall>,
    utils_available: &mut bool,
    now: Instant,
) -> Vec<(u64, i32)> {
    let mut queries: Vec<(u64, ApiCallKind)> = Vec::new();
    let mut rem_map: Vec<usize> = Vec::new();
    let mut ins_map: Vec<usize> = Vec::new();
    for (idx, r) in pending_removals.iter().enumerate() {
        if let RemovalPhase::Unsubscribing { handle, .. } = r.phase {
            queries.push((handle, ApiCallKind::Unsubscribe));
            rem_map.push(idx);
        }
    }
    for (idx, i) in pending_installs.iter().enumerate() {
        if let InstallPhase::Subscribing { handle, .. } = i.phase {
            queries.push((handle, ApiCallKind::Subscribe));
            ins_map.push(idx);
        }
    }
    if queries.is_empty() {
        return Vec::new();
    }

    let statuses = ops.poll_calls(&queries);
    let rem_count = rem_map.len();
    for (pos, &idx) in rem_map.iter().enumerate() {
        let status = statuses.get(pos).copied().unwrap_or(ApiCallStatus::Unavailable);
        let (sent_at, attempts) = match pending_removals[idx].phase {
            RemovalPhase::Unsubscribing { sent_at, attempts, .. } => (sent_at, attempts),
            _ => continue,
        };
        let settle = |rpc_confirmed, fail_if_subscribed| RemovalPhase::Settling {
            started_at: now,
            unsubscribed_since: None,
            rpc_confirmed,
            fail_if_subscribed,
        };
        match resolve_rpc_status(status, sent_at, attempts, now) {
            RpcResolution::StillPending => {}
            RpcResolution::Confirmed => pending_removals[idx].phase = settle(true, None),
            RpcResolution::Unavailable => {
                *utils_available = false;
                pending_removals[idx].phase = settle(false, None);
            }
            RpcResolution::RetryAfter(wait) => {
                pending_removals[idx].phase = RemovalPhase::Queued { ready_at: now + wait, attempts };
            }
            RpcResolution::PermanentFail(code) => {
                pending_removals[idx].retried_in_settle = true;
                pending_removals[idx].phase = settle(false, Some(code));
            }
            RpcResolution::TimedOut => pending_removals[idx].phase = settle(false, None),
        }
    }

    let mut newly_subscribed_dls: Vec<u64> = Vec::new();
    let mut failed_indices: Vec<(usize, i32)> = Vec::new();
    for (offset, &idx) in ins_map.iter().enumerate() {
        let status = statuses
            .get(rem_count + offset)
            .copied()
            .unwrap_or(ApiCallStatus::Unavailable);
        let (sent_at, attempts) = match pending_installs[idx].phase {
            InstallPhase::Subscribing { sent_at, attempts, .. } => (sent_at, attempts),
            _ => continue,
        };
        let start_dl = || InstallPhase::Downloading {
            queued_at: now,
            last_progress_at: now,
            last_trigger_at: now,
            last_bytes: 0,
            was_downloading: false,
        };
        match resolve_rpc_status(status, sent_at, attempts, now) {
            RpcResolution::StillPending => {}
            RpcResolution::Confirmed | RpcResolution::TimedOut => {
                newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                pending_installs[idx].phase = start_dl();
            }
            RpcResolution::Unavailable => {
                *utils_available = false;
                newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                pending_installs[idx].phase = start_dl();
            }
            RpcResolution::RetryAfter(wait) => {
                pending_installs[idx].phase = InstallPhase::Queued { ready_at: now + wait, attempts };
            }
            RpcResolution::PermanentFail(code) => failed_indices.push((idx, code)),
        }
    }

    if !newly_subscribed_dls.is_empty() {
        ops.trigger_downloads(&newly_subscribed_dls);
    }

    failed_indices
        .into_iter()
        .rev()
        .map(|(idx, code)| (pending_installs.remove(idx).workshop_id, code))
        .collect()
}

