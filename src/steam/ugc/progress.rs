use super::batch::{InstallPhase, PendingInstall, PendingRemoval, PendingUpdate, RemovalPhase};
use crate::model::progress::{BatchEstimate, Step};


/// Share of a download's fixed overhead done at each step: asked for (an
/// update's `DownloadItem`), subscribed or queued in Steam, bytes all in and
/// unpacking.
pub(super) const DL_STEP_REQUESTED: f32 = 0.2;
const DL_STEP_SUBSCRIBING: f32 = 0.25;
pub(super) const DL_STEP_QUEUED: f32 = 0.35;
pub(super) const DL_STEP_UNPACKING: f32 = 0.8;

/// Where one download stands, for weighting batch progress.
#[derive(Debug, Clone, Copy)]
pub(super) struct DownloadLoad {
    /// Expected seconds: fixed overhead plus bytes over speed.
    pub(super) weight: f32,
    /// Bytes expected, until Steam reports the real total.
    pub(super) bytes: f32,
    /// Share of the bytes received.
    pub(super) byte_frac: f32,
    /// Share of the fixed overhead done (subscribe, queue, unpack).
    pub(super) step_frac: f32,
    /// Steam is downloading this item right now.
    pub(super) active: bool,
}

impl DownloadLoad {
    pub(super) fn new(est: &BatchEstimate, bytes: f32) -> Self {
        Self {
            weight: est.download_weight(bytes),
            bytes,
            byte_frac: 0.0,
            step_frac: 0.0,
            active: false,
        }
    }

    /// Takes Steam's real byte total, returning the change in weight.
    pub(super) fn observe_total(&mut self, est: &BatchEstimate, total: u64) -> f32 {
        if total == 0 || (total as f32 - self.bytes).abs() < 1.0 {
            return 0.0;
        }
        let old = self.weight;
        self.bytes = total as f32;
        self.weight = est.download_weight(self.bytes);
        self.weight - old
    }

    /// Share of this item's weight done.
    pub(super) fn frac(&self, est: &BatchEstimate) -> f32 {
        let overhead = est.download_secs.min(self.weight);
        let byte_part = (self.weight - overhead).max(0.0);
        ((overhead * self.step_frac + byte_part * self.byte_frac) / self.weight.max(1e-3)).clamp(0.0, 1.0)
    }
}

/// Share of a removal done, and whether Steam is working on it.
pub(super) fn removal_frac(phase: &RemovalPhase) -> (f32, bool) {
    match phase {
        RemovalPhase::Queued { .. } => (0.0, false),
        RemovalPhase::Unsubscribing { .. } => (0.3, true),
        RemovalPhase::Settling { unsubscribed_since: Some(_), .. } => (0.85, true),
        RemovalPhase::Settling { .. } => (0.5, true),
    }
}

/// Work left in a batch, in expected seconds: `(left, under_way)`. Items
/// are weighted by expected seconds; `under_way` is the part being worked on
/// right now. Steam downloads one item at a time; between two downloads the
/// next queued one counts as under way.
pub(super) fn batch_load(
    removals: &[PendingRemoval],
    installs: &[PendingInstall],
    updates: &[PendingUpdate],
    est: &BatchEstimate,
) -> (f32, f32) {
    let mut remaining = 0.0f32;
    let mut in_flight = 0.0f32;
    for r in removals {
        let (frac, busy) = removal_frac(&r.phase);
        let left = r.weight * (1.0 - frac);
        remaining += left;
        if busy {
            in_flight += left;
        }
    }
    let downloading = installs.iter().any(|i| i.load.active || matches!(i.phase, InstallPhase::Subscribing { .. }))
        || updates.iter().any(|u| u.load.active);
    let mut next_up_taken = downloading;
    let loads = installs
        .iter()
        .map(|i| {
            let subscribing = matches!(i.phase, InstallPhase::Subscribing { .. });
            let mut load = i.load;
            if subscribing {
                load.step_frac = load.step_frac.max(DL_STEP_SUBSCRIBING);
            }
            (load, matches!(i.phase, InstallPhase::Queued { .. }), subscribing)
        })
        .chain(updates.iter().map(|u| (u.load, false, false)));
    for (load, queued, subscribing) in loads {
        let left = load.weight * (1.0 - load.frac(est));
        remaining += left;
        if load.active || subscribing {
            in_flight += left;
        } else if !queued && !next_up_taken {
            next_up_taken = true;
            in_flight += left;
        }
    }
    (remaining, in_flight)
}

/// Turns the work left into a share done that never goes back. When Steam
/// reveals a download is bigger or smaller than expected, the work left is
/// rescaled from where the bar already is instead of moving what is done.
#[derive(Debug, Clone, Copy)]
pub(super) struct BatchScale {
    pub(super) anchor_done: f32,
    pub(super) anchor_left: f32,
    pub(super) done: f32,
    pub(super) rescale: bool,
}

impl BatchScale {
    pub(super) fn new(total: f32) -> Self {
        Self {
            anchor_done: 0.0,
            anchor_left: total.max(1e-3),
            done: 0.0,
            rescale: false,
        }
    }

    /// An item's expected size changed.
    pub(super) fn resized(&mut self) {
        self.rescale = true;
    }

    pub(super) fn step(&mut self, left: f32, under_way: f32) -> Step {
        if self.rescale {
            self.anchor_done = self.done;
            self.anchor_left = left.max(1e-3);
            self.rescale = false;
        }
        let span = 1.0 - self.anchor_done;
        let done = (self.anchor_done + span * (1.0 - left / self.anchor_left)).clamp(self.done, 1.0);
        self.done = done;
        Step {
            done,
            ceiling: (done + span * under_way / self.anchor_left).clamp(done, 1.0),
            eta: under_way,
        }
    }
}

pub(super) fn queued_suffix(len: usize) -> String {
    if len > 1 {
        format!(" (+{} queued)", len - 1)
    } else {
        String::new()
    }
}

pub(super) struct BatchLabelCtx<'a> {
    pub(super) done_plus: usize,
    pub(super) total: usize,
    pub(super) remaining: usize,
    pub(super) active_downloads: usize,
    pub(super) spotlight_dl: Option<(bool, String, u64, u64)>,
    pub(super) pending_removals: &'a [PendingRemoval],
    pub(super) pending_installs: &'a [PendingInstall],
    pub(super) pending_updates: &'a [PendingUpdate],
}

pub(super) fn format_batch_label(ctx: BatchLabelCtx<'_>) -> String {
    let BatchLabelCtx {
        done_plus,
        total,
        remaining,
        active_downloads,
        spotlight_dl,
        pending_removals,
        pending_installs,
        pending_updates,
    } = ctx;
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

