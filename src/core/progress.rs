//! Progress for long jobs (Apply, Rollback, Delete, mod updates, refresh).
//!
//! A job is a list of stages, each weighted by how many seconds it usually
//! takes. A worker reports where it really is (`fraction`), how far the shown
//! bar may run ahead because that work is already under way (`ceiling`), and
//! how long reaching the ceiling should take (`eta`). The UI's `Meter` turns
//! those sparse reports into a bar that keeps moving without passing the
//! ceiling. Stage durations are learned: after each successful job a moving
//! average per stage goes into one small `timings.json`.

use crate::util::atomic_fs::atomic_write;
use crate::platform::paths::AppDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

/// One progress report, in shares of the whole job (0..=1).
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// Work really done.
    pub fraction: f32,
    /// Work done once everything already under way finishes.
    pub ceiling: f32,
    /// Seconds reaching `ceiling` should take.
    pub eta: f32,
    pub label: String,
}

impl Progress {
    /// A report with nothing under way.
    pub fn at(fraction: f32, label: impl Into<String>) -> Self {
        Self {
            fraction,
            ceiling: fraction,
            eta: 0.0,
            label: label.into(),
        }
    }
}

/// Progress inside one stage, in shares of that stage (0..=1).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Step {
    pub done: f32,
    pub ceiling: f32,
    /// Seconds reaching `ceiling` should take.
    pub eta: f32,
}

impl Step {
    /// `done` of `total` equal parts finished, the next one under way.
    pub fn counted(done: usize, total: usize, secs_each: f32) -> Self {
        let total = total.max(1) as f32;
        let done = (done as f32).min(total);
        Self {
            done: done / total,
            ceiling: ((done + 1.0) / total).min(1.0),
            eta: secs_each,
        }
    }
}

// Stage keys. A key is also the name its learned duration is stored under.
pub const SYNC_PREPARE: &str = "sync.prepare";
pub const STEAM_OPEN: &str = "steam.open";
pub const UPDATE_CHECK: &str = "update.check";
pub const BATCH: &str = "batch";
pub const SYNC_FINISH: &str = "sync.finish";
pub const UPDATE_FINISH: &str = "update.finish";
pub const DELETE_FINISH: &str = "delete.finish";
pub const REFRESH_SCAN: &str = "refresh.scan";
pub const REFRESH_COLLECTIONS: &str = "refresh.collections";
pub const REFRESH_METADATA: &str = "refresh.metadata";
pub const REFRESH_AUTHORS: &str = "refresh.authors";
pub const REFRESH_SAVE: &str = "refresh.save";
// Per-item costs learned from batches.
pub const ITEM_REMOVAL: &str = "item.removal";
pub const ITEM_DOWNLOAD: &str = "item.download";
pub const BYTES_PER_SEC: &str = "download.bytes_per_sec";

/// First-run guesses, replaced by measurements as jobs finish.
fn default_secs(key: &str) -> f32 {
    match key {
        SYNC_PREPARE => 0.3,
        STEAM_OPEN => 1.5,
        UPDATE_CHECK => 1.5,
        SYNC_FINISH => 0.8,
        UPDATE_FINISH => 0.4,
        DELETE_FINISH => 0.4,
        REFRESH_SCAN => 0.6,
        REFRESH_COLLECTIONS => 1.0,
        REFRESH_METADATA => 1.5,
        REFRESH_AUTHORS => 0.8,
        REFRESH_SAVE => 0.3,
        ITEM_REMOVAL => 0.4,
        ITEM_DOWNLOAD => 1.5,
        BYTES_PER_SEC => 12.0 * 1024.0 * 1024.0,
        _ => 1.0,
    }
}

/// Weight of the newest measurement in the moving average.
const LEARN_RATE: f32 = 0.35;

/// Learned stage durations and download speed: a handful of numbers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Timings {
    #[serde(default)]
    secs: HashMap<String, f32>,
}

impl Timings {
    pub fn get(&self, key: &str) -> f32 {
        self.secs
            .get(key)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| default_secs(key))
    }

    fn learn(&mut self, key: &str, value: f32) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        let value = if key == BYTES_PER_SEC {
            value.clamp(64.0 * 1024.0, 2.0 * 1024.0 * 1024.0 * 1024.0)
        } else {
            value.clamp(0.02, 600.0)
        };
        let next = match self.secs.get(key) {
            Some(old) if old.is_finite() && *old > 0.0 => old + (value - old) * LEARN_RATE,
            _ => value,
        };
        self.secs.insert(key.to_string(), next);
    }
}

/// Loaded once per process; jobs read a copy and write measurements back.
static TIMINGS: Mutex<Option<Timings>> = Mutex::new(None);

fn timings_path(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir.join("timings.json")
}

/// The learned timings (read from disk the first time only).
pub fn timings(dirs: &AppDirs) -> Timings {
    let mut slot = TIMINGS.lock().unwrap_or_else(|e| e.into_inner());
    slot.get_or_insert_with(|| {
        std::fs::read_to_string(timings_path(dirs))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    })
    .clone()
}

/// Folds measurements into the learned timings and saves them (one small write).
pub fn learn(dirs: &AppDirs, samples: &[(&str, f32)]) {
    if samples.is_empty() {
        return;
    }
    let mut current = timings(dirs);
    for (key, value) in samples {
        current.learn(key, *value);
    }
    let json = serde_json::to_vec(&current).unwrap_or_default();
    *TIMINGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(current);
    if dirs.ensure_all().is_ok() {
        let _ = atomic_write(&timings_path(dirs), &json, false);
    }
}

#[derive(Debug, Clone)]
struct Stage {
    key: &'static str,
    secs: f32,
    /// Its measured duration is worth remembering (a batch's is computed instead).
    learn: bool,
    entered: Option<Instant>,
    took: Option<f32>,
}

/// Maps a job's stages onto one 0..=1 bar and reports through `emit`.
pub struct Tracker {
    stages: Vec<Stage>,
    current: Option<usize>,
    emit: Box<dyn FnMut(Progress) + Send>,
    last_label: String,
}

impl Tracker {
    /// `stages` lists every stage key in order, each weighted by its learned duration.
    pub fn new(
        timings: &Timings,
        stages: &[&'static str],
        emit: impl FnMut(Progress) + Send + 'static,
    ) -> Self {
        Self {
            stages: stages
                .iter()
                .map(|&key| Stage {
                    key,
                    secs: if key == BATCH { 1.0 } else { timings.get(key) },
                    learn: key != BATCH,
                    entered: None,
                    took: None,
                })
                .collect(),
            current: None,
            emit: Box::new(emit),
            last_label: String::new(),
        }
    }

    /// Sets a stage's expected seconds (a batch's, once its items are known).
    pub fn set_secs(&mut self, key: &str, secs: f32) {
        if let Some(stage) = self.stages.iter_mut().find(|s| s.key == key) {
            stage.secs = secs.max(0.05);
        }
    }

    fn total(&self) -> f32 {
        self.stages.iter().map(|s| s.secs).sum::<f32>().max(1e-3)
    }

    /// Start and share of the bar for stage `idx`.
    fn span(&self, idx: usize) -> (f32, f32) {
        let total = self.total();
        let start: f32 = self.stages[..idx].iter().map(|s| s.secs).sum();
        (start / total, self.stages[idx].secs / total)
    }

    /// Ends the current stage without reporting anything (its time is kept).
    pub fn close(&mut self) {
        if let Some(idx) = self.current.take()
            && let Some(at) = self.stages[idx].entered
        {
            self.stages[idx].took = Some(at.elapsed().as_secs_f32());
        }
    }

    /// Moves on to stage `key` (stages skipped on the way count as instant).
    pub fn enter(&mut self, key: &str, label: impl Into<String>) {
        let Some(idx) = self.stages.iter().position(|s| s.key == key) else {
            return;
        };
        self.close();
        for stage in &mut self.stages[..idx] {
            if stage.took.is_none() {
                stage.took = Some(0.0);
            }
        }
        self.current = Some(idx);
        self.stages[idx].entered = Some(Instant::now());
        let secs = self.stages[idx].secs;
        self.report(
            Step {
                done: 0.0,
                ceiling: 1.0,
                eta: secs,
            },
            label.into(),
        );
    }

    /// Moves on to stage `key`, keeping the label shown last.
    pub fn enter_keep_label(&mut self, key: &str) {
        let label = self.last_label.clone();
        self.enter(key, label);
    }

    /// Reports progress inside the current stage.
    pub fn step(&mut self, step: Step, label: impl Into<String>) {
        self.report(step, label.into());
    }

    fn report(&mut self, step: Step, label: String) {
        let Some(idx) = self.current else {
            return;
        };
        let (start, share) = self.span(idx);
        let done = step.done.clamp(0.0, 1.0);
        let fraction = (start + share * done).clamp(0.0, 1.0);
        let ceiling = (start + share * step.ceiling.clamp(done, 1.0)).clamp(fraction, 1.0);
        self.last_label.clone_from(&label);
        (self.emit)(Progress {
            fraction,
            ceiling,
            eta: step.eta.max(0.0),
            label,
        });
    }

    /// Reports the job finished.
    pub fn complete(&mut self, label: impl Into<String>) {
        self.close();
        (self.emit)(Progress::at(1.0, label));
    }

    /// Measured durations of the stages run so far that are worth learning
    /// (stages skipped on the way count as 0 s; stages never reached are left out).
    pub fn measured(&self) -> Vec<(&'static str, f32)> {
        self.stages
            .iter()
            .filter(|s| s.learn)
            .filter_map(|s| s.took.map(|t| (s.key, t)))
            .collect()
    }
}

/// What one Steam batch is expected to cost, item by item.
#[derive(Debug, Clone)]
pub struct BatchEstimate {
    /// Seconds of batch time one removal takes.
    pub removal_secs: f32,
    /// Seconds of batch time one download takes beside its bytes (subscribe, queue, unpack).
    pub download_secs: f32,
    pub bytes_per_sec: f32,
    /// Download sizes in bytes from the Web API, by Workshop ID.
    pub sizes: HashMap<u64, u64>,
}

/// Download size assumed for an item without a known size.
const DEFAULT_ITEM_BYTES: u64 = 8 * 1024 * 1024;
/// An update fetches only changed files; this share of the full size is assumed.
const UPDATE_BYTES_SHARE: f32 = 0.35;

impl Default for BatchEstimate {
    fn default() -> Self {
        Self::from_timings(&Timings::default(), HashMap::new())
    }
}

impl BatchEstimate {
    pub fn from_timings(timings: &Timings, sizes: HashMap<u64, u64>) -> Self {
        Self {
            removal_secs: timings.get(ITEM_REMOVAL),
            download_secs: timings.get(ITEM_DOWNLOAD),
            bytes_per_sec: timings.get(BYTES_PER_SEC),
            sizes,
        }
    }

    /// Bytes expected for a new install or an update of `wid`.
    pub fn bytes_for(&self, wid: u64, update: bool) -> f32 {
        let full = self
            .sizes
            .get(&wid)
            .copied()
            .filter(|s| *s > 0)
            .unwrap_or(DEFAULT_ITEM_BYTES) as f32;
        if update {
            full * UPDATE_BYTES_SHARE
        } else {
            full
        }
    }

    /// Seconds a download of `bytes` costs.
    pub fn download_weight(&self, bytes: f32) -> f32 {
        self.download_secs + bytes / self.bytes_per_sec.max(1.0)
    }

    /// Expected seconds of a whole batch.
    pub fn batch_secs(&self, removals: usize, installs: &[u64], updates: &[u64]) -> f32 {
        removals as f32 * self.removal_secs
            + installs
                .iter()
                .map(|&w| self.download_weight(self.bytes_for(w, false)))
                .sum::<f32>()
            + updates
                .iter()
                .map(|&w| self.download_weight(self.bytes_for(w, true)))
                .sum::<f32>()
    }
}

/// What a finished batch measured, to learn per-item costs from.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BatchStats {
    pub removals: usize,
    /// Seconds from the batch start until its last removal finished.
    pub removal_wall: f32,
    pub downloads: usize,
    /// Seconds from the batch start until its last download finished.
    pub download_wall: f32,
    /// Bytes Steam reported for finished downloads.
    pub bytes: u64,
    /// Seconds during which Steam was actively downloading.
    pub active_download_secs: f32,
}

impl BatchStats {
    /// Per-item measurements worth learning (only from batches big enough to say something).
    pub fn measured(&self, est: &BatchEstimate) -> Vec<(&'static str, f32)> {
        let mut out = Vec::new();
        if self.removals > 0 && self.removal_wall > 0.0 {
            out.push((ITEM_REMOVAL, self.removal_wall / self.removals as f32));
        }
        let mut bps = est.bytes_per_sec;
        if self.bytes >= 4 * 1024 * 1024 && self.active_download_secs >= 1.0 {
            bps = self.bytes as f32 / self.active_download_secs;
            out.push((BYTES_PER_SEC, bps));
        }
        if self.downloads > 0 && self.download_wall > 0.0 {
            let byte_secs = self.bytes as f32 / bps.max(1.0);
            let overhead = (self.download_wall - byte_secs).max(0.1) / self.downloads as f32;
            out.push((ITEM_DOWNLOAD, overhead));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    fn capture() -> (
        Arc<StdMutex<Vec<Progress>>>,
        impl FnMut(Progress) + Send + 'static,
    ) {
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        (seen, move |p| sink.lock().unwrap().push(p))
    }

    fn timings_with(pairs: &[(&str, f32)]) -> Timings {
        let mut t = Timings::default();
        for (k, v) in pairs {
            t.secs.insert((*k).to_string(), *v);
        }
        t
    }

    #[test]
    fn stages_split_the_bar_by_expected_seconds() {
        let t = timings_with(&[(SYNC_PREPARE, 1.0), (STEAM_OPEN, 1.0), (SYNC_FINISH, 1.0)]);
        let (seen, sink) = capture();
        let mut tracker = Tracker::new(&t, &[SYNC_PREPARE, STEAM_OPEN, BATCH, SYNC_FINISH], sink);
        tracker.set_secs(BATCH, 7.0);
        tracker.enter(STEAM_OPEN, "open");
        tracker.enter(BATCH, "batch");
        tracker.step(
            Step {
                done: 0.5,
                ceiling: 0.75,
                eta: 2.0,
            },
            "half",
        );
        tracker.complete("done");
        let seen = seen.lock().unwrap();
        // Entering Steam open: 1 s of 10 done, the stage's 1 s under way.
        assert!((seen[0].fraction - 0.1).abs() < 1e-5);
        assert!((seen[0].ceiling - 0.2).abs() < 1e-5);
        assert!((seen[0].eta - 1.0).abs() < 1e-5);
        // Half the 7 s batch: 2 + 3.5 of 10.
        assert!((seen[2].fraction - 0.55).abs() < 1e-5);
        assert!((seen[2].ceiling - (0.2 + 0.7 * 0.75)).abs() < 1e-5);
        assert_eq!(seen[3], Progress::at(1.0, "done"));
    }

    #[test]
    fn reports_never_leave_zero_to_one_and_ceiling_never_trails() {
        let (seen, sink) = capture();
        let mut tracker =
            Tracker::new(&Timings::default(), &[REFRESH_SCAN, REFRESH_METADATA], sink);
        tracker.enter(REFRESH_METADATA, "x");
        tracker.step(
            Step {
                done: 1.7,
                ceiling: 0.2,
                eta: -3.0,
            },
            "bad",
        );
        let p = seen.lock().unwrap().last().cloned().unwrap();
        assert!(p.fraction <= 1.0 && p.ceiling >= p.fraction && p.eta >= 0.0);
    }

    #[test]
    fn skipped_stages_are_learned_as_instant_and_batches_are_not_learned() {
        let mut tracker = Tracker::new(
            &Timings::default(),
            &[REFRESH_SCAN, REFRESH_METADATA, BATCH, REFRESH_SAVE],
            |_| {},
        );
        tracker.enter(REFRESH_SCAN, "scan");
        tracker.enter(REFRESH_SAVE, "save");
        tracker.complete("ok");
        let measured = tracker.measured();
        assert_eq!(measured.len(), 3);
        // Stages never reached are not learned as instant.
        let mut early = Tracker::new(&Timings::default(), &[REFRESH_SCAN, REFRESH_SAVE], |_| {});
        early.enter(REFRESH_SCAN, "scan");
        early.close();
        assert_eq!(
            early.measured().iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![REFRESH_SCAN]
        );
        assert!(
            measured
                .iter()
                .any(|(k, v)| *k == REFRESH_METADATA && *v == 0.0)
        );
        assert!(!measured.iter().any(|(k, _)| *k == BATCH));
    }

    #[test]
    fn learning_moves_towards_new_measurements_and_ignores_nonsense() {
        let mut t = Timings::default();
        t.learn(STEAM_OPEN, 3.0);
        assert!((t.get(STEAM_OPEN) - 3.0).abs() < 1e-5);
        t.learn(STEAM_OPEN, 1.0);
        assert!((t.get(STEAM_OPEN) - 2.3).abs() < 1e-5);
        t.learn(STEAM_OPEN, f32::NAN);
        t.learn(STEAM_OPEN, -1.0);
        assert!((t.get(STEAM_OPEN) - 2.3).abs() < 1e-5);
    }

    #[test]
    fn big_mods_weigh_more_than_small_ones() {
        let est = BatchEstimate::from_timings(
            &Timings::default(),
            HashMap::from([(1, 2 * 1024 * 1024 * 1024), (2, 5 * 1024)]),
        );
        let big = est.download_weight(est.bytes_for(1, false));
        let small = est.download_weight(est.bytes_for(2, false));
        assert!(big > small * 50.0, "big {big} small {small}");
        // Unknown sizes still cost something.
        assert!(est.download_weight(est.bytes_for(3, false)) > small);
    }

    #[test]
    fn batch_stats_learn_speed_and_overheads() {
        let est = BatchEstimate::default();
        let stats = BatchStats {
            removals: 4,
            removal_wall: 2.0,
            downloads: 2,
            download_wall: 12.0,
            bytes: 100 * 1024 * 1024,
            active_download_secs: 10.0,
        };
        let m: HashMap<_, _> = stats.measured(&est).into_iter().collect();
        assert!((m[ITEM_REMOVAL] - 0.5).abs() < 1e-5);
        assert!((m[BYTES_PER_SEC] - 10.0 * 1024.0 * 1024.0).abs() < 1.0);
        assert!((m[ITEM_DOWNLOAD] - 1.0).abs() < 1e-3);
        // Tiny downloads say nothing about speed.
        let tiny = BatchStats {
            bytes: 1000,
            active_download_secs: 0.2,
            ..stats
        };
        assert!(!tiny.measured(&est).iter().any(|(k, _)| *k == BYTES_PER_SEC));
    }

    #[test]
    fn counted_steps_put_the_next_part_under_way() {
        let s = Step::counted(1, 4, 0.5);
        assert_eq!(
            s,
            Step {
                done: 0.25,
                ceiling: 0.5,
                eta: 0.5
            }
        );
        assert_eq!(Step::counted(4, 4, 0.5).ceiling, 1.0);
    }
}
