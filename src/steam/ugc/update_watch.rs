use super::{
    ITEM_STATE_DOWNLOAD_PENDING, ITEM_STATE_DOWNLOADING, ITEM_STATE_INSTALLED,
    ITEM_STATE_NEEDS_UPDATE, RETRIGGER_INTERVAL,
};
use std::time::{Duration, Instant};

/// Shared stall/progress clock for any item waiting in Steam's serial download queue
/// (used by both `InstallPhase::Downloading` and `UpdateWatch`).
#[derive(Debug, Clone)]
pub(super) struct QueueDownloadClock {
    pub(super) last_progress_at: Instant,
    pub(super) last_bytes: u64,
    pub(super) was_downloading: bool,
}

impl QueueDownloadClock {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            last_progress_at: now,
            last_bytes: 0,
            was_downloading: false,
        }
    }

    /// True when the item either just entered `ITEM_STATE_DOWNLOADING` or advanced bytes.
    pub(super) fn poll_shows_progress(&self, is_actively_downloading: bool, dl: Option<(u64, u64)>) -> bool {
        (is_actively_downloading && !self.was_downloading)
            || dl.is_some_and(|(got, _)| got > self.last_bytes)
    }

    /// Records the current tick's download state and byte count.
    /// Returns `true` if `last_progress_at` advanced (queue handoff or byte growth).
    pub(super) fn observe(
        &mut self,
        is_actively_downloading: bool,
        dl: Option<(u64, u64)>,
        now: Instant,
    ) -> bool {
        let mut progressed = false;
        if is_actively_downloading && !self.was_downloading {
            self.last_progress_at = now;
            progressed = true;
        }
        self.was_downloading = is_actively_downloading;
        if let Some((got, _)) = dl
            && got > self.last_bytes
        {
            self.last_bytes = got;
            self.last_progress_at = now;
            progressed = true;
        }
        progressed
    }

    /// Evaluates whether this item timed out, keeping queued items anchored to
    /// `queue_progress_at` so they receive a full timeout once active.
    pub(super) fn is_stalled(
        &mut self,
        is_actively_downloading: bool,
        queue_busy: bool,
        queue_progress_at: Instant,
        now: Instant,
        timeout: Duration,
    ) -> bool {
        if is_actively_downloading {
            now.duration_since(self.last_progress_at) > timeout
        } else {
            self.last_progress_at = self.last_progress_at.max(queue_progress_at);
            !queue_busy && now.duration_since(self.last_progress_at) > timeout
        }
    }

    pub(super) fn bump(&mut self, at: Instant) {
        self.last_progress_at = self.last_progress_at.max(at);
    }
}

/// What one polled item update has come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdateVerdict {
    Waiting { retrigger: bool },
    /// `true` when Steam was seen downloading it.
    Done(bool),
    Stalled,
}

/// Follows one `DownloadItem` request through Steam's item state flags. Right
/// after the request Steam may still report the old copy as installed and
/// clean, so "done" needs either a download seen and then settled, or a quiet
/// grace period *after* a retrigger was actually sent and waited out.
#[derive(Debug, Clone)]
pub(super) struct UpdateWatch {
    pub(super) clock: QueueDownloadClock,
    pub(super) saw_busy: bool,
    pub(super) idle_since: Option<Instant>,
    pub(super) clean_since: Option<Instant>,
    pub(super) retriggered: bool,
    pub(super) fraction: f32,
}

pub(super) const UPDATE_SETTLE: Duration = Duration::from_secs(1);
pub(super) const UPDATE_QUIET_GRACE: Duration = Duration::from_secs(8);
pub(super) const UPDATE_RETRIGGER_AFTER: Duration = RETRIGGER_INTERVAL;

impl UpdateWatch {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            clock: QueueDownloadClock::new(now),
            saw_busy: false,
            idle_since: None,
            clean_since: None,
            retriggered: false,
            fraction: 0.0,
        }
    }

    /// Records that a retrigger `DownloadItem` was actually sent to Steam and
    /// resets the quiet grace window so Steam has a full window to react.
    pub(super) fn mark_retriggered(&mut self) {
        self.retriggered = true;
        self.clean_since = None;
    }

    #[cfg(test)]
    pub(super) fn observe(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
    ) -> UpdateVerdict {
        self.observe_in_queue(state, dl, now, timeout, self.clock.last_progress_at, false)
    }

    pub(super) fn observe_in_queue(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
        queue_progress_at: Instant,
        any_download_active: bool,
    ) -> UpdateVerdict {
        let is_actively_downloading = (state & ITEM_STATE_DOWNLOADING) != 0;
        let busy = state
            & (ITEM_STATE_NEEDS_UPDATE | ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)
            != 0;
        self.clock.observe(is_actively_downloading, dl, now);
        if busy {
            self.saw_busy = true;
            self.clean_since = None;
        }
        if any_download_active {
            self.idle_since = None;
        }
        if let Some((got, tot)) = dl {
            self.fraction = (got as f32 / tot.max(1) as f32).clamp(0.0, 0.99);
        }
        if !busy && state & ITEM_STATE_INSTALLED != 0 {
            if self.saw_busy {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_SETTLE {
                    return UpdateVerdict::Done(true);
                }
                return UpdateVerdict::Waiting { retrigger: false };
            } else if !any_download_active && self.retriggered {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_QUIET_GRACE {
                    return UpdateVerdict::Done(false);
                }
            } else {
                self.clean_since = None;
            }
        }
        if self.clock.is_stalled(
            is_actively_downloading,
            any_download_active,
            queue_progress_at,
            now,
            timeout,
        ) {
            return UpdateVerdict::Stalled;
        }
        let retrigger = if !any_download_active && !self.saw_busy && !self.retriggered {
            let idle = *self.idle_since.get_or_insert(now);
            now.duration_since(idle) >= UPDATE_RETRIGGER_AFTER
        } else {
            false
        };
        UpdateVerdict::Waiting { retrigger }
    }
}
