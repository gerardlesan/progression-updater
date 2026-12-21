//! Pure state machine, deck curation, layout math and motion for the Mod
//! Discovery carousel shown when Delta is empty.
//!
//! Every row is always on the move: it steps one card (sometimes two) in its
//! own direction, rows alternating left and right, with at most a blink
//! between steps. Rows keep their own column offset and step rhythm, so the
//! grid never lines up. New mods enter on each row's leading edge, drawn from a
//! shuffled deck so nothing on screen repeats.
//!
//! Pointing at a row eases just that row to a stop; selecting a card or a
//! covering modal stops them all. Dragging scrubs only the row under the
//! pointer and a throw coasts that row to the nearest card. Focus, selection,
//! dimming and image fade-ins are springs or timed, and settle completely, so
//! a fully stopped carousel draws no frames.
//!
//! GPUI snaps every painted edge to whole device pixels, so card sizes, gaps,
//! row offsets and scroll positions are whole pixels and each row moves as one
//! unit. Steps move several pixels per frame, never a sub-pixel crawl.

use crate::core::diff::ActiveModItem;
use crate::rimworld::local_mods::{LocalModIndex, ModSource};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of rows (reached on tall windows).
pub const MAX_ROWS: usize = 4;

/// Room kept above the cards for the "Everything is up to date" message.
pub const HEADER_H: f32 = 64.0;

/// Horizontal and vertical separation between cards (px); tweak to adjust spacing.
pub const CARD_GAP_X: f32 = 22.0;
pub const CARD_GAP_Y: f32 = 24.0;

/// Pointer travel before a press becomes a drag rather than a click.
pub const DRAG_THRESHOLD_PX: f32 = 6.0;

/// Duration of a one-card step, per row; rows differ so they never sync up.
/// Kept brisk enough that whole-pixel snapping advances multiple pixels per
/// frame through most of the glide instead of crawling at sub-pixel speed.
pub(super) const STEP_S: [f64; MAX_ROWS] = [1.05, 1.28, 0.94, 1.16];

/// Column offset of each row, as a fraction of a card stride.
pub(super) const ROW_PHASE: [f32; MAX_ROWS] = [0.0, 0.31, 0.12, 0.45];

/// Longest breath between two steps of a row (random, from zero).
pub(super) const STEP_GAP_MAX_S: f64 = 1.55;

/// Chance that a step moves two cards instead of one.
pub(super) const DOUBLE_STEP_CHANCE: f64 = 0.22;

/// Friction deceleration (px/s²) and maximum brake time when a moving row
/// drags to a stop on hover or selection, giving rows real physical mass.
const STOP_DECEL_PX_S2: f32 = 480.0;
pub(super) const STOP_MAX_S: f64 = 0.45;

/// Wait before a row that was paused moves again.
pub(super) const RESUME_S: f64 = 0.35;

/// Under reduced motion rows jump one card at a time, this far apart.
pub(super) const REDUCED_MOTION_GAP_S: f64 = 3.0;

/// How long the ambient spotlight stays on one card.
pub(super) const SPOTLIGHT_S: f64 = 4.5;

/// Hover dwell before the preview pane follows the hovered card.
pub(super) const PREVIEW_DWELL_S: f64 = 0.04;

/// Fade-in time of a card's artwork once its texture is ready.
pub const IMAGE_FADE_S: f64 = 0.15;

/// Finite ease-out durations (seconds). Continuous GPU effects (glow, shadow,
/// border, dim) glide a bit slower while pixel-snapped card size finishes
/// cleanly in lockstep with whole-pixel steps so there is no late jump.
pub(super) const FOCUS_S: f32 = 0.19;
pub(super) const FOCUS_GEO_S: f32 = 0.125;
pub(super) const SELECT_S: f32 = 0.17;
pub(super) const SELECT_GEO_S: f32 = 0.105;
pub(super) const DIM_S: f32 = 0.20;

/// Throws: fastest release speed honoured, and the deceleration of the coast.
pub(super) const FLING_MAX_PX_S: f32 = 3200.0;
const FLING_DECEL_PX_S2: f32 = 4200.0;

/// Card scale when spotlit or hovered, and when selected.
pub const AMBIENT_SCALE: f32 = 1.06;
pub const SELECTED_SCALE: f32 = 1.10;

/// Cards kept ready beyond the entering edge, so thumbnails load in time.
pub(super) const PREFETCH_SLOTS: i32 = 3;

/// Step timing curve: gentle ease-in and ease-out without a long flat
/// dead-zone that causes 1-pixel stepping on whole-pixel displays.
pub(super) const STEP_CURVE: CubicBezier = CubicBezier::new(0.28, 0.0, 0.22, 1.0);

/// Well-known invisible libraries / plumbing mods deprioritized in discovery so
/// the carousel favors curious, visual content mods.
pub(super) const DEPRIORITIZED_PACKAGE_SUBSTRINGS: &[&str] = &[
    "brrainz.harmony",
    "unlimitedhugs.hugslib",
    "imranfish.xmlextensions",
    "oskarpotocki.vanillafactionsexpanded.core",
    "redmattis.betterprerequisites",
    "jecstools",
    "krkr.rocketman",
    "notooshabby.rocketman",
    "taranchuk.performanceoptimizer",
    "dubwise.dubsperformanceanalyzer",
    "ferny.loadthemlast",
    "zetrith.prepatcher",
    "bs.performance",
    "adaptive.storage.framework",
];

#[derive(Debug, Clone)]
pub struct DiscoveryCandidate {
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub source_image_path: Option<PathBuf>,
    /// Compressed carousel thumbnail, once generated.
    pub thumb: Option<Arc<Path>>,
    /// Precomputed cache key for `thumb` (`0` when `thumb` is `None`).
    pub thumb_key: u64,
    pub(super) thumb_requested: bool,
    pub(super) thumb_failed: bool,
}

impl DiscoveryCandidate {
    pub fn new(
        preview_key: String,
        title: String,
        author: String,
        source_image_path: Option<PathBuf>,
    ) -> Self {
        Self {
            preview_key,
            title,
            author,
            source_image_path,
            thumb: None,
            thumb_key: 0,
            thumb_requested: false,
            thumb_failed: false,
        }
    }
}

mod helpers;
mod interaction;
mod motion;
pub use helpers::{build_candidates, fingerprint_active};
use helpers::*;
pub use motion::{CarouselMetrics, DiscoveryEvent, DiscoveryRow, DiscoveryTile, TileRect, Tween};
use motion::*;

/// Pure discovery carousel state. Time is passed in as seconds (`t`) on any
/// monotonic clock, which keeps every behavior deterministic in tests.
pub struct DiscoveryState {
    pub(super) candidates: Vec<DiscoveryCandidate>,
    pub(super) key_index: HashMap<String, usize>,
    pub(super) known_thumbs: HashMap<String, Arc<Path>>,
    pub(super) failed_thumbs: HashSet<String>,
    pub(super) deck: Vec<usize>,
    pub(super) deck_cursor: usize,
    pub(super) rng: Rng64,
    pub(super) next_tile_id: u64,
    pub(super) pool_fingerprint: u64,

    pub rows: Vec<DiscoveryRow>,
    pub metrics: Option<CarouselMetrics>,

    /// Clicked/pinned tile.
    pub selected: Option<u64>,
    /// Tile under the pointer.
    pub hovered: Option<u64>,
    /// Row band under the pointer (cards or the gaps between them).
    pub pointer_row: Option<usize>,
    /// Ambient spotlight when nothing is selected or hovered.
    pub spotlight: Option<u64>,
    pub dim: Tween,

    /// Modal open or window inactive: stop every row.
    pub suspended: bool,
    /// `0.0` under reduced motion (rows jump instead of gliding), else `1.0`.
    pub motion_scale: f32,

    pub(super) clock: f64,
    pub(super) spotlight_until: f64,
    pub(super) preview_due: Option<(f64, u64)>,
    pub(super) drag: Option<DragTracker>,
    pub(super) events: Vec<DiscoveryEvent>,
    pub(super) thumb_requests: Vec<(String, PathBuf)>,
}

impl Default for DiscoveryState {
    fn default() -> Self {
        Self::new_with_seed(default_entropy_seed())
    }
}

impl DiscoveryState {
    pub fn new_with_seed(seed: u64) -> Self {
        Self {
            candidates: Vec::new(),
            key_index: HashMap::new(),
            known_thumbs: HashMap::new(),
            failed_thumbs: HashSet::new(),
            deck: Vec::new(),
            deck_cursor: 0,
            rng: Rng64::new(seed),
            next_tile_id: 1,
            pool_fingerprint: 0,
            rows: Vec::new(),
            metrics: None,
            selected: None,
            hovered: None,
            pointer_row: None,
            spotlight: None,
            dim: Tween::default(),
            suspended: false,
            motion_scale: 1.0,
            clock: 0.0,
            spotlight_until: 0.0,
            preview_due: None,
            drag: None,
            events: Vec::new(),
            thumb_requests: Vec::new(),
        }
    }

    pub fn candidate(&self, idx: usize) -> &DiscoveryCandidate {
        &self.candidates[idx]
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.moved)
    }

    pub fn is_pressed(&self) -> bool {
        self.drag.is_some()
    }

    /// Whether row `r` is held still: by a selection, a press or drag on a card
    /// in that row, a suspension, or the pointer hovering a card in that row.
    /// Empty space between cards does not pause the row.
    pub(super) fn row_paused(&self, r: usize, hovered_row: Option<usize>) -> bool {
        self.selected.is_some()
            || self.drag.as_ref().is_some_and(|d| d.row == Some(r))
            || self.suspended
            || hovered_row == Some(r)
    }

    pub(super) fn hovered_row(&self) -> Option<usize> {
        self.hovered
            .and_then(|id| self.find_tile(id))
            .map(|(r, _)| r)
    }

    pub(super) fn can_rotate_spotlight(&self) -> bool {
        !self.suspended && self.selected.is_none() && self.hovered.is_none() && self.drag.is_none()
    }

    /// Which tile wears the focus lift: selected > hovered > spotlight.
    pub fn active_focus_tile_id(&self) -> Option<u64> {
        self.selected.or(self.hovered).or(self.spotlight)
    }

    pub fn find_tile(&self, tile_id: u64) -> Option<(usize, &DiscoveryTile)> {
        self.rows.iter().enumerate().find_map(|(r, row)| {
            row.tiles.iter().find(|t| t.id == tile_id).map(|t| (r, t))
        })
    }

    pub(super) fn find_tile_mut(&mut self, tile_id: u64) -> Option<&mut DiscoveryTile> {
        self.rows
            .iter_mut()
            .find_map(|row| row.tiles.iter_mut().find(|t| t.id == tile_id))
    }

    /// Unscaled x of a tile (whole pixels).
    pub(super) fn tile_x(&self, m: &CarouselMetrics, r: usize, tile: &DiscoveryTile) -> f32 {
        m.row_x0(r) + tile.slot as f32 * m.stride + self.rows[r].scroll.round()
    }

    pub fn take_events(&mut self) -> Vec<DiscoveryEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    pub fn take_thumb_requests(&mut self) -> Vec<(String, PathBuf)> {
        std::mem::take(&mut self.thumb_requests)
    }

    // ─── Pool ───

    /// Replaces the candidate pool when the active mod list changed (`fingerprint`
    /// differs). Returns whether the pool was rebuilt.
    pub fn set_pool(
        &mut self,
        fingerprint: u64,
        candidates: Vec<DiscoveryCandidate>,
        t: f64,
    ) -> bool {
        if fingerprint == self.pool_fingerprint && !self.candidates.is_empty() {
            return false;
        }
        self.pool_fingerprint = fingerprint;
        self.set_candidates(candidates, t);
        true
    }

    /// Replaces the candidate pool unconditionally (also used by unit tests).
    pub fn set_candidates(&mut self, mut candidates: Vec<DiscoveryCandidate>, t: f64) {
        for cand in &mut candidates {
            if let Some(p) = self.known_thumbs.get(&cand.preview_key).cloned() {
                cand.thumb_key = super::thumbs::path_cache_key(&p);
                cand.thumb = Some(p);
            }
            cand.thumb_failed = self.failed_thumbs.contains(&cand.preview_key);
        }
        self.key_index = candidates
            .iter()
            .enumerate()
            .map(|(i, c)| (c.preview_key.clone(), i))
            .collect();
        self.candidates = candidates;
        self.deck.clear();
        self.deck_cursor = 0;
        self.clear_interaction();
        self.rows.clear();
        if self.candidates.is_empty() {
            return;
        }
        self.refill_deck();
        if let Some(m) = self.metrics {
            self.populate(m, t);
        }
    }

    /// Records a generated (or failed) compressed thumbnail.
    pub fn thumb_ready(&mut self, preview_key: &str, path: Option<PathBuf>) {
        let idx = self.key_index.get(preview_key).copied();
        match path {
            Some(p) => {
                let p: Arc<Path> = Arc::from(p.as_path());
                let key = super::thumbs::path_cache_key(&p);
                self.known_thumbs.insert(preview_key.to_string(), p.clone());
                if let Some(i) = idx {
                    self.candidates[i].thumb_key = key;
                    self.candidates[i].thumb = Some(p);
                }
            }
            None => {
                self.failed_thumbs.insert(preview_key.to_string());
                if let Some(i) = idx {
                    self.candidates[i].thumb_failed = true;
                }
            }
        }
    }

    // ─── Viewport ───

    /// Applies the measured canvas size. A new row or column count rebuilds the
    /// rows; a pure size change keeps every card and rescales the motion.
    pub fn set_viewport(&mut self, canvas_w: f32, canvas_h: f32, t: f64) {
        let next = CarouselMetrics::compute(canvas_w, canvas_h);
        let prev = self.metrics.replace(next);
        if self.candidates.is_empty() {
            return;
        }
        match prev {
            Some(prev) if prev.same_grid(&next) && !self.rows.is_empty() => {
                if prev.stride != next.stride {
                    let f = next.stride / prev.stride;
                    for row in &mut self.rows {
                        row.rescale(f);
                        row.rebase(next.stride);
                    }
                }
                self.fill_rows(next);
            }
            _ => self.populate(next, t),
        }
    }

    pub(super) fn populate(&mut self, m: CarouselMetrics, t: f64) {
        self.clear_interaction();
        self.rows = (0..m.rows)
            .map(|r| DiscoveryRow::new(if r % 2 == 0 { 1.0 } else { -1.0 }))
            .collect();
        self.fill_rows(m);
        // Rows set off a little apart so they never start in lockstep.
        for r in 0..self.rows.len() {
            let delay = 0.25 + self.rng.next_f64() * 0.45;
            self.rows[r].next_at = Some(t + delay);
        }
        self.clock = t;
        self.pick_spotlight(m, t);
    }

    pub(super) fn clear_interaction(&mut self) {
        self.selected = None;
        self.hovered = None;
        self.spotlight = None;
        self.preview_due = None;
        self.drag = None;
        self.dim = Tween::default();
    }

    // ─── Clock ───

    /// Advances row motion, springs and timers to model time `t`.
    pub fn advance(&mut self, t: f64) {
        let dt = (t - self.clock).clamp(0.0, 1.0 / 20.0) as f32;
        self.clock = self.clock.max(t);
        if self.candidates.is_empty() || self.rows.is_empty() {
            return;
        }
        let Some(m) = self.metrics else {
            return;
        };

        // Rows (skip only the single row currently being scrubbed by a drag).
        let dragged_row = self.drag.as_ref().filter(|d| d.moved).and_then(|d| d.row);
        let hovered_row = self.hovered_row();
        for r in 0..self.rows.len() {
            if dragged_row == Some(r) {
                continue;
            }
            let paused = self.row_paused(r, hovered_row);
            self.run_row(r, t, paused);
            let row = &self.rows[r];
            if !paused && row.seg.is_none() && row.next_at.is_some_and(|n| t >= n) {
                self.start_step(r, m, t);
                self.run_row(r, t, paused);
            }
            self.rows[r].rebase(m.stride);
        }
        self.fill_rows(m);

        // Ambient spotlight: moves on after a while, or before its card leaves.
        if self.can_rotate_spotlight()
            && (t >= self.spotlight_until
                || (self.spotlight.is_some() && !self.spotlight_comfortable(m)))
        {
            self.pick_spotlight(m, t);
        }

        // Hover-driven preview (also fires after the pointer left the card, which
        // stays spotlit, so the pane always matches the lifted card).
        if let Some((due, id)) = self.preview_due
            && t >= due
        {
            self.preview_due = None;
            if self.active_focus_tile_id() == Some(id)
                && self.selected.is_none()
                && let Some((_, tile)) = self.find_tile(id)
            {
                let key = self.candidates[tile.cand].preview_key.clone();
                self.events.push(DiscoveryEvent::Preview(key));
            }
        }

        // Focus, selection and dim tweens.
        let active = self.active_focus_tile_id();
        let selected = self.selected;
        let focus_s = FOCUS_S * self.motion_scale;
        let focus_geo_s = FOCUS_GEO_S * self.motion_scale;
        let select_s = SELECT_S * self.motion_scale;
        let select_geo_s = SELECT_GEO_S * self.motion_scale;
        let dim_s = DIM_S * self.motion_scale;
        for row in &mut self.rows {
            for tile in &mut row.tiles {
                let is_sel = Some(tile.id) == selected;
                let focus_goal = if is_sel || Some(tile.id) == active {
                    1.0
                } else {
                    0.0
                };
                let select_goal = if is_sel { 1.0 } else { 0.0 };
                tile.focus.step(focus_goal, focus_s, dt);
                tile.focus_geo.step(focus_goal, focus_geo_s, dt);
                tile.select.step(select_goal, select_s, dt);
                tile.select_geo.step(select_goal, select_geo_s, dt);
            }
        }
        let dim_goal = if self.selected.is_some() { 1.0 } else { 0.0 };
        self.dim.step(dim_goal, dim_s, dt);
    }

    /// Plays row `r`'s current move at `t`: a pause turns a step into a short
    /// stop, and a finished move schedules the next step.
    pub(super) fn run_row(&mut self, r: usize, t: f64, paused: bool) {
        let row = &mut self.rows[r];
        let Some(mut seg) = row.seg else {
            if paused {
                row.next_at = None;
            } else if row.next_at.is_none() {
                row.next_at = Some(t + RESUME_S);
            }
            return;
        };
        if paused && seg.interruptible && t < seg.end() {
            let v = seg.velocity_at(t);
            let at = seg.value_at(t);
            let stop_s = if self.motion_scale <= 0.0 || v.abs() < 4.0 {
                0.0
            } else {
                (f64::from(v.abs() / STOP_DECEL_PX_S2))
                    .min(STOP_MAX_S)
                    * f64::from(self.motion_scale)
            };
            seg = Segment {
                from: at,
                to: at + v * stop_s as f32 * 0.5,
                start: t,
                duration: stop_s,
                curve: Curve::Coast,
                interruptible: false,
                then_wait: RESUME_S,
            };
            row.seg = Some(seg);
        }
        row.scroll = seg.value_at(t);
        if t >= seg.end() {
            row.seg = None;
            row.next_at = (!paused).then(|| seg.end() + seg.then_wait);
        }
    }

    /// Starts row `r`'s next step: to the next card boundary in its direction
    /// (sometimes the one after), at the row's own pace.
    pub(super) fn start_step(&mut self, r: usize, m: CarouselMetrics, t: f64) {
        let double = self.rng.next_f64() < DOUBLE_STEP_CHANCE;
        let jitter = 0.92 + 0.16 * self.rng.next_f64();
        let gap = self.rng.next_f64() * STEP_GAP_MAX_S;
        let reduced = self.motion_scale <= 0.0;
        let row = &mut self.rows[r];
        let s = row.scroll / m.stride;
        let mut cards = if row.dir > 0.0 {
            (s + 0.3).ceil()
        } else {
            (s - 0.3).floor()
        };
        if double && !reduced {
            cards += row.dir;
        }
        let to = cards * m.stride;
        let dist = ((to - row.scroll).abs() / m.stride).max(0.1);
        let duration = if reduced {
            0.0
        } else {
            STEP_S[r % MAX_ROWS] * jitter * f64::from(dist.sqrt())
        };
        row.seg = Some(Segment {
            from: row.scroll,
            to,
            start: t,
            duration,
            curve: Curve::Step,
            interruptible: true,
            then_wait: if reduced { REDUCED_MOTION_GAP_S } else { gap },
        });
        row.next_at = None;
    }

    /// Whether something is moving or settling, so the view must keep drawing.
    pub fn needs_frames(&self, t: f64) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        if self.rows.iter().any(|r| r.seg.is_some()) {
            return true;
        }
        let dim_goal = if self.selected.is_some() { 1.0 } else { 0.0 };
        if !self.dim.is_settled(dim_goal) {
            return true;
        }
        let active = self.active_focus_tile_id();
        let selected = self.selected;
        self.rows.iter().flat_map(|r| &r.tiles).any(|tile| {
            let is_sel = Some(tile.id) == selected;
            let lifted = Some(tile.id) == active || is_sel;
            let fg = if lifted { 1.0 } else { 0.0 };
            let sg = if is_sel { 1.0 } else { 0.0 };
            !tile.focus.is_settled(fg)
                || !tile.focus_geo.is_settled(fg)
                || !tile.select.is_settled(sg)
                || !tile.select_geo.is_settled(sg)
                || tile.image_ready_at.is_some_and(|at| t - at < IMAGE_FADE_S)
        })
    }

    /// Next model time something will happen while no frames are drawn.
    pub fn next_deadline(&self) -> Option<f64> {
        if self.rows.is_empty() {
            return None;
        }
        // A row released since the last frame has no step queued yet: wake now.
        let hovered_row = self.hovered_row();
        let steps = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.seg.is_none())
            .filter_map(|(i, r)| match r.next_at {
                Some(at) => Some(at),
                None => (!self.row_paused(i, hovered_row)).then_some(self.clock),
            });
        let spotlight = self
            .can_rotate_spotlight()
            .then_some(self.spotlight_until);
        let preview = self.preview_due.map(|(due, _)| due);
        steps
            .chain(spotlight)
            .chain(preview)
            .min_by(f64::total_cmp)
    }

    /// Restarts the rows shortly after the carousel becomes visible again.
    pub fn on_shown(&mut self, t: f64) {
        self.clock = self.clock.max(t);
        for r in 0..self.rows.len() {
            if self.rows[r].seg.is_none() {
                let delay = RESUME_S + self.rng.next_f64() * 0.3;
                self.rows[r].next_at = Some(t + delay);
            }
        }
        self.spotlight_until = self.spotlight_until.max(t + 1.0);
    }

    // ─── Rows ───

    /// Keeps every row covered with cards from just past the leaving edge to a
    /// few cards past the entering edge, dropping the ones that scrolled away.
    pub(super) fn fill_rows(&mut self, m: CarouselMetrics) {
        let mut present: Option<HashSet<usize>> = None;
        for r in 0..self.rows.len() {
            let x0 = m.row_x0(r) + self.rows[r].scroll.round();
            let first = ((-m.card_w - x0) / m.stride).floor() as i32 + 1;
            let last = ((m.canvas_w - x0) / m.stride).ceil() as i32 - 1;
            let (lo, hi) = if self.rows[r].dir > 0.0 {
                (first - PREFETCH_SLOTS, last + 1)
            } else {
                (first - 1, last + PREFETCH_SLOTS)
            };
            let tiles = &self.rows[r].tiles;
            let covered = tiles.first().is_some_and(|f| f.slot >= lo - 1 && f.slot <= lo)
                && tiles.last().is_some_and(|l| l.slot >= hi && l.slot <= hi + 1);
            if covered {
                continue;
            }
            let present = present.get_or_insert_with(|| self.present_candidates());
            let mut removed = Vec::new();
            self.rows[r].tiles.retain(|tile| {
                let keep = (lo - 1..=hi + 1).contains(&tile.slot);
                if !keep {
                    removed.push((tile.id, tile.cand));
                }
                keep
            });
            for (id, cand) in removed {
                present.remove(&cand);
                self.clear_stale_refs(id);
            }
            let have: HashSet<i32> = self.rows[r].tiles.iter().map(|t| t.slot).collect();
            for slot in lo..=hi {
                if !have.contains(&slot) {
                    self.spawn_tile(r, slot, present);
                }
            }
            self.rows[r].tiles.sort_by_key(|t| t.slot);
        }
    }

    pub(super) fn clear_stale_refs(&mut self, removed: u64) {
        if self.hovered == Some(removed) {
            self.hovered = None;
        }
        if self.spotlight == Some(removed) {
            self.spotlight = None;
        }
        if self.selected == Some(removed) {
            self.selected = None;
        }
        if self.preview_due.is_some_and(|(_, id)| id == removed) {
            self.preview_due = None;
        }
    }

    // ─── Pointer ───

}

#[cfg(test)]
mod tests;
