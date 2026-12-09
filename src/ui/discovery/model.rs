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

use crate::diff::ActiveModItem;
use crate::local_mods::{LocalModIndex, ModSource};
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
const STEP_S: [f64; MAX_ROWS] = [1.05, 1.28, 0.94, 1.16];

/// Column offset of each row, as a fraction of a card stride.
const ROW_PHASE: [f32; MAX_ROWS] = [0.0, 0.31, 0.12, 0.45];

/// Longest breath between two steps of a row (random, from zero).
const STEP_GAP_MAX_S: f64 = 1.55;

/// Chance that a step moves two cards instead of one.
const DOUBLE_STEP_CHANCE: f64 = 0.22;

/// Friction deceleration (px/s²) and maximum brake time when a moving row
/// drags to a stop on hover or selection, giving rows real physical mass.
const STOP_DECEL_PX_S2: f32 = 480.0;
const STOP_MAX_S: f64 = 0.45;

/// Wait before a row that was paused moves again.
const RESUME_S: f64 = 0.35;

/// Under reduced motion rows jump one card at a time, this far apart.
const REDUCED_MOTION_GAP_S: f64 = 3.0;

/// How long the ambient spotlight stays on one card.
const SPOTLIGHT_S: f64 = 4.5;

/// Hover dwell before the preview pane follows the hovered card.
const PREVIEW_DWELL_S: f64 = 0.04;

/// Fade-in time of a card's artwork once its texture is ready.
pub const IMAGE_FADE_S: f64 = 0.15;

/// Finite ease-out durations (seconds). Continuous GPU effects (glow, shadow,
/// border, dim) glide a bit slower while pixel-snapped card size finishes
/// cleanly in lockstep with whole-pixel steps so there is no late jump.
const FOCUS_S: f32 = 0.19;
const FOCUS_GEO_S: f32 = 0.125;
const SELECT_S: f32 = 0.17;
const SELECT_GEO_S: f32 = 0.105;
const DIM_S: f32 = 0.20;

/// Throws: fastest release speed honoured, and the deceleration of the coast.
const FLING_MAX_PX_S: f32 = 3200.0;
const FLING_DECEL_PX_S2: f32 = 4200.0;

/// Card scale when spotlit or hovered, and when selected.
pub const AMBIENT_SCALE: f32 = 1.06;
pub const SELECTED_SCALE: f32 = 1.10;

/// Cards kept ready beyond the entering edge, so thumbnails load in time.
const PREFETCH_SLOTS: i32 = 3;

/// Step timing curve: gentle ease-in and ease-out without a long flat
/// dead-zone that causes 1-pixel stepping on whole-pixel displays.
const STEP_CURVE: CubicBezier = CubicBezier::new(0.28, 0.0, 0.22, 1.0);

/// Well-known invisible libraries / plumbing mods deprioritized in discovery so
/// the carousel favors curious, visual content mods.
const DEPRIORITIZED_PACKAGE_SUBSTRINGS: &[&str] = &[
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
    thumb_requested: bool,
    thumb_failed: bool,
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

/// Finite-duration quadratic ease-out tween. Starts fast and lands cleanly at
/// its exact goal without an exponential tail that triggers late pixel jumps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    pub value: f32,
    from: f32,
    goal: f32,
    progress: f32,
}

impl Default for Tween {
    fn default() -> Self {
        Self {
            value: 0.0,
            from: 0.0,
            goal: 0.0,
            progress: 1.0,
        }
    }
}

impl Tween {
    fn step(&mut self, goal: f32, duration: f32, dt: f32) {
        if (goal - self.goal).abs() > 1e-4 {
            self.from = self.value;
            self.goal = goal;
            self.progress = 0.0;
        }
        if self.progress >= 1.0 || duration <= 0.0 {
            self.value = self.goal;
            self.progress = 1.0;
            return;
        }
        self.progress = (self.progress + dt / duration).min(1.0);
        let p = self.progress;
        let eased = 1.0 - (1.0 - p) * (1.0 - p);
        self.value = self.from + (self.goal - self.from) * eased;
    }

    fn is_settled(&self, goal: f32) -> bool {
        (self.goal - goal).abs() <= 1e-4 && self.progress >= 1.0
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveryTile {
    pub id: u64,
    /// Index into the candidate pool.
    pub cand: usize,
    /// Column slot within the row; x = row origin + slot·stride + scroll.
    pub slot: i32,
    pub focus: Tween,
    pub focus_geo: Tween,
    pub select: Tween,
    pub select_geo: Tween,
    /// Model time at which the artwork texture became available.
    pub image_ready_at: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Curve {
    /// Eased in and out (a step from standstill to standstill).
    Step,
    /// Starts at full speed and decelerates evenly (a stop or a throw).
    Coast,
}

/// One timed move of a row's scroll.
#[derive(Debug, Clone, Copy)]
struct Segment {
    from: f32,
    to: f32,
    start: f64,
    duration: f64,
    curve: Curve,
    /// Pausing the row turns the move into a short stop.
    interruptible: bool,
    /// Wait after the move before the next step.
    then_wait: f64,
}

impl Segment {
    fn end(&self) -> f64 {
        self.start + self.duration
    }

    fn value_at(&self, t: f64) -> f32 {
        let p = if self.duration <= 0.0 {
            1.0
        } else {
            ((t - self.start) / self.duration).clamp(0.0, 1.0) as f32
        };
        let eased = match self.curve {
            Curve::Step => STEP_CURVE.ease(p),
            Curve::Coast => 1.0 - (1.0 - p) * (1.0 - p),
        };
        self.from + (self.to - self.from) * eased
    }

    fn velocity_at(&self, t: f64) -> f32 {
        if self.duration <= 0.0 {
            return 0.0;
        }
        let h = 1.0 / 480.0;
        (self.value_at(t + h) - self.value_at(t - h)) / (2.0 * h as f32)
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveryRow {
    pub tiles: Vec<DiscoveryTile>,
    /// Horizontal offset (px) applied to every tile of the row, kept within
    /// one stride by folding whole strides into the tiles' slots.
    pub scroll: f32,
    /// `1.0` moves right, `-1.0` moves left.
    pub dir: f32,
    seg: Option<Segment>,
    /// When the next step starts (`None` while paused or moving).
    next_at: Option<f64>,
    drag_base: f32,
    /// Whole strides folded out of `scroll`.
    shift: i64,
}

impl DiscoveryRow {
    fn new(dir: f32) -> Self {
        Self {
            tiles: Vec::new(),
            scroll: 0.0,
            dir,
            seg: None,
            next_at: None,
            drag_base: 0.0,
            shift: 0,
        }
    }

    #[cfg(test)]
    fn is_moving(&self) -> bool {
        self.seg.is_some()
    }

    /// Total distance travelled (px).
    #[cfg(test)]
    fn travel(&self, stride: f32) -> f64 {
        self.shift as f64 * f64::from(stride) + f64::from(self.scroll)
    }

    /// Folds whole strides of `scroll` into the slots; positions don't change.
    fn rebase(&mut self, stride: f32) {
        let k = (self.scroll / stride).trunc() as i32;
        if k == 0 {
            return;
        }
        let d = k as f32 * stride;
        self.scroll -= d;
        self.drag_base -= d;
        if let Some(seg) = self.seg.as_mut() {
            seg.from -= d;
            seg.to -= d;
        }
        for tile in &mut self.tiles {
            tile.slot += k;
        }
        self.shift += i64::from(k);
    }

    fn rescale(&mut self, f: f32) {
        self.scroll *= f;
        self.drag_base *= f;
        if let Some(seg) = self.seg.as_mut() {
            seg.from *= f;
            seg.to *= f;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CarouselMetrics {
    pub canvas_w: f32,
    pub canvas_h: f32,
    pub rows: usize,
    pub cols: usize,
    pub card_w: f32,
    pub card_h: f32,
    pub gap_x: f32,
    pub gap_y: f32,
    pub stride: f32,
    /// Left margin of a centred row of `cols` cards.
    pub side: f32,
    pub top: f32,
    pub fade_w: f32,
}

impl CarouselMetrics {
    /// Whole-pixel geometry for a canvas of `canvas_w`×`canvas_h`: 1–4 rows by
    /// height, 16:9 cards sized so about `cols` fit across, centred below
    /// [`HEADER_H`] of room for the message above them.
    pub fn compute(canvas_w: f32, canvas_h: f32) -> Self {
        let w = canvas_w.floor().max(240.0);
        let h = canvas_h.floor().max(120.0);
        // Cards are laid out below the header room.
        let avail = (h - HEADER_H).max(120.0);

        let rows: usize = if avail >= 660.0 {
            4
        } else if avail >= 480.0 {
            3
        } else if avail >= 300.0 {
            2
        } else {
            1
        }
        .min(MAX_ROWS);

        let pad_y = 20.0;
        let gap_y = CARD_GAP_Y;
        let card_h_max = ((avail - pad_y * 2.0 - gap_y * (rows as f32 - 1.0)) / rows as f32)
            .floor()
            .clamp(64.0, 168.0);
        let card_w_max = (card_h_max * 16.0 / 9.0).floor();

        let gap_x = CARD_GAP_X;
        let side_min = 36.0;
        let usable = (w - side_min * 2.0).max(120.0);
        let fit = |cols: usize| ((usable - gap_x * (cols as f32 - 1.0)) / cols as f32).floor();
        let mut cols = ((usable + gap_x) / (card_w_max + gap_x)).ceil().max(1.0) as usize;
        while cols > 1 && fit(cols) < 150.0 {
            cols -= 1;
        }
        let card_w = fit(cols).min(card_w_max).max(96.0);
        let card_h = (card_w * 9.0 / 16.0).round();

        let stride = card_w + gap_x;
        let row_w = cols as f32 * card_w + (cols as f32 - 1.0) * gap_x;
        let side = ((w - row_w) / 2.0).floor().max(0.0);
        let total_h = rows as f32 * card_h + (rows as f32 - 1.0) * gap_y;
        let top = HEADER_H + ((avail - total_h) / 2.0).floor().max(0.0);
        let fade_w = (w * 0.06).round().clamp(36.0, 110.0);

        Self {
            canvas_w: w,
            canvas_h: h,
            rows,
            cols,
            card_w,
            card_h,
            gap_x,
            gap_y,
            stride,
            side,
            top,
            fade_w,
        }
    }

    pub fn row_top(&self, row_idx: usize) -> f32 {
        self.top + row_idx as f32 * (self.card_h + self.gap_y)
    }

    /// x of slot 0 of a row at zero scroll (whole pixels).
    pub fn row_x0(&self, row_idx: usize) -> f32 {
        self.side + (ROW_PHASE[row_idx % MAX_ROWS] * self.stride).round()
    }

    /// The row whose band (card plus half the gaps around it) contains `y`.
    pub fn row_at(&self, y: f32) -> Option<usize> {
        (0..self.rows).find(|&r| {
            let top = self.row_top(r) - self.gap_y / 2.0;
            y >= top && y < top + self.card_h + self.gap_y
        })
    }

    fn same_grid(&self, other: &Self) -> bool {
        self.rows == other.rows && self.cols == other.cols
    }
}

/// A card's painted rectangle (whole pixels) and the values its visuals use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileRect {
    pub id: u64,
    pub cand: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub focus: f32,
    pub select: f32,
    pub selected: bool,
    pub image_ready_at: Option<f64>,
}

impl TileRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickOutcome {
    /// Selected a tile (stops the rows, darkens others, opens its preview).
    Selected(String),
    /// Dismissed the selection (undarkens the others, does NOT select another).
    Unselected,
    Noop,
}

/// Things the view must forward to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// Show this mod in the preview pane.
    Preview(String),
}

#[derive(Debug, Clone)]
struct DragTracker {
    start_x: f32,
    last_x: f32,
    last_t: f64,
    moved: bool,
    velocity: f32,
    pressed_tile: Option<u64>,
    row: Option<usize>,
}

/// Pure discovery carousel state. Time is passed in as seconds (`t`) on any
/// monotonic clock, which keeps every behavior deterministic in tests.
pub struct DiscoveryState {
    candidates: Vec<DiscoveryCandidate>,
    key_index: HashMap<String, usize>,
    known_thumbs: HashMap<String, Arc<Path>>,
    failed_thumbs: HashSet<String>,
    deck: Vec<usize>,
    deck_cursor: usize,
    rng: Rng64,
    next_tile_id: u64,
    pool_fingerprint: u64,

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

    clock: f64,
    spotlight_until: f64,
    preview_due: Option<(f64, u64)>,
    drag: Option<DragTracker>,
    events: Vec<DiscoveryEvent>,
    thumb_requests: Vec<(String, PathBuf)>,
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
    fn row_paused(&self, r: usize, hovered_row: Option<usize>) -> bool {
        self.selected.is_some()
            || self.drag.as_ref().is_some_and(|d| d.row == Some(r))
            || self.suspended
            || hovered_row == Some(r)
    }

    fn hovered_row(&self) -> Option<usize> {
        self.hovered
            .and_then(|id| self.find_tile(id))
            .map(|(r, _)| r)
    }

    fn can_rotate_spotlight(&self) -> bool {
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

    fn find_tile_mut(&mut self, tile_id: u64) -> Option<&mut DiscoveryTile> {
        self.rows
            .iter_mut()
            .find_map(|row| row.tiles.iter_mut().find(|t| t.id == tile_id))
    }

    /// Unscaled x of a tile (whole pixels).
    fn tile_x(&self, m: &CarouselMetrics, r: usize, tile: &DiscoveryTile) -> f32 {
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

    fn populate(&mut self, m: CarouselMetrics, t: f64) {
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

    fn clear_interaction(&mut self) {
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
    fn run_row(&mut self, r: usize, t: f64, paused: bool) {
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
    fn start_step(&mut self, r: usize, m: CarouselMetrics, t: f64) {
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
    fn fill_rows(&mut self, m: CarouselMetrics) {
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

    fn clear_stale_refs(&mut self, removed: u64) {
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

    /// Pointer entered `tile` (or left every tile into empty space with `None`).
    pub fn hover(&mut self, tile_id: Option<u64>, t: f64) {
        let tile_id = if self.is_dragging() { None } else { tile_id };
        if self.hovered == tile_id {
            return;
        }
        self.clock = self.clock.max(t);
        self.hovered = tile_id;
        match tile_id {
            Some(id) => {
                self.spotlight = None;
                if self.selected.is_none() {
                    self.preview_due = Some((t + PREVIEW_DWELL_S, id));
                }
            }
            None => {
                // Leaving a card into empty space unfocuses it cleanly instead
                // of keeping it spotlit until another card is entered.
                self.spotlight = None;
                self.preview_due = None;
                self.spotlight_until = t + SPOTLIGHT_S * 0.6;
            }
        }
    }

    /// Pointer moved to (`tile`, `row`) of the canvas, or left it (`None`s).
    /// Returns whether anything changed.
    pub fn pointer_at(&mut self, tile_id: Option<u64>, row: Option<usize>, t: f64) -> bool {
        let changed = self.hovered != tile_id || self.pointer_row != row;
        self.pointer_row = row;
        self.hover(tile_id, t);
        changed
    }

    pub fn pointer_down(&mut self, x: f32, tile_id: Option<u64>, t: f64) {
        // Only pressing an actual card can start a row drag; empty space
        // between cards cannot be dragged or clicked to select a card.
        let row = tile_id.and_then(|id| self.find_tile(id).map(|(r, _)| r));
        self.drag = Some(DragTracker {
            start_x: x,
            last_x: x,
            last_t: t,
            moved: false,
            velocity: 0.0,
            pressed_tile: tile_id,
            row,
        });
    }

    /// Moves an active drag, scrubbing only the pressed row. Returns `true`
    /// when that row moved.
    pub fn pointer_move(&mut self, x: f32, t: f64) -> bool {
        let Some(m) = self.metrics else {
            return false;
        };
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        let Some(row_idx) = drag.row.filter(|&r| r < self.rows.len()) else {
            return false;
        };
        if !drag.moved {
            if (x - drag.start_x).abs() < DRAG_THRESHOLD_PX {
                return false;
            }
            drag.moved = true;
            drag.start_x = x;
            drag.last_x = x;
            drag.last_t = t;
            // Grab only this row where it is, even mid-step.
            let row = &mut self.rows[row_idx];
            if let Some(seg) = row.seg.take() {
                row.scroll = seg.value_at(t);
            }
            row.next_at = None;
            row.drag_base = row.scroll;
            self.selected = None;
            self.hovered = None;
            self.preview_due = None;
        }
        let dt = ((t - drag.last_t) as f32).max(0.004);
        let inst = (x - drag.last_x) / dt;
        drag.velocity = drag.velocity * 0.6 + inst * 0.4;
        drag.last_x = x;
        drag.last_t = t;
        let dx = x - drag.start_x;
        let row = &mut self.rows[row_idx];
        row.scroll = row.drag_base + dx;
        row.rebase(m.stride);
        self.fill_rows(m);
        true
    }

    /// Ends a pointer gesture: a drag coasts on with the throw; a click applies
    /// the selection semantics.
    pub fn pointer_up(&mut self, t: f64) -> ClickOutcome {
        let Some(drag) = self.drag.take() else {
            return ClickOutcome::Noop;
        };
        if drag.moved {
            if let Some(row_idx) = drag.row {
                self.release_drag(row_idx, drag.velocity, t);
            }
            return ClickOutcome::Noop;
        }
        self.handle_click(drag.pressed_tile)
    }

    /// Drops a press (pointer left, tab switched, modal opened).
    pub fn cancel_drag(&mut self, t: f64) {
        if let Some(drag) = self.drag.take()
            && drag.moved
            && let Some(row_idx) = drag.row
        {
            self.release_drag(row_idx, 0.0, t);
        }
    }

    /// Lets the dragged row coast on with the release speed to a card boundary,
    /// then carry on in its own direction.
    fn release_drag(&mut self, row_idx: usize, velocity: f32, t: f64) {
        let Some(m) = self.metrics else {
            return;
        };
        let Some(row) = self.rows.get_mut(row_idx) else {
            return;
        };
        let scale = f64::from(self.motion_scale);
        let v = velocity.clamp(-FLING_MAX_PX_S, FLING_MAX_PX_S);
        let s = row.scroll;
        let seg = if v.abs() < 80.0 {
            let to = (s / m.stride).round() * m.stride;
            let dist = (to - s).abs() / m.stride;
            Segment {
                from: s,
                to,
                start: t,
                duration: 0.3 * f64::from(dist.sqrt()).max(0.3) * scale,
                curve: Curve::Step,
                interruptible: false,
                then_wait: RESUME_S,
            }
        } else {
            let natural = v * (v.abs() / FLING_DECEL_PX_S2).clamp(0.25, 0.9) * 0.5;
            let mut to = ((s + natural) / m.stride).round() * m.stride;
            if (to - s) * v <= 0.0 {
                to += m.stride * v.signum();
            }
            let duration = (2.0 * (to - s).abs() / v.abs()).clamp(0.18, 1.1);
            Segment {
                from: s,
                to,
                start: t,
                duration: f64::from(duration) * scale,
                curve: Curve::Coast,
                interruptible: false,
                then_wait: RESUME_S,
            }
        };
        row.seg = Some(seg);
        row.next_at = None;
    }

    /// Selection semantics:
    /// - While a card is selected, any click only unselects it (so switching to
    ///   another card takes two clicks).
    /// - Otherwise clicking a card selects it, stops the rows, darkens the
    ///   others and opens its preview.
    pub fn handle_click(&mut self, clicked_tile: Option<u64>) -> ClickOutcome {
        if self.selected.is_some() {
            self.selected = None;
            self.spotlight = None;
            if let Some(h) = self.hovered {
                self.preview_due = Some((self.clock + PREVIEW_DWELL_S, h));
            }
            self.spotlight_until = self.clock + SPOTLIGHT_S;
            return ClickOutcome::Unselected;
        }
        let Some(tile_id) = clicked_tile else {
            return ClickOutcome::Noop;
        };
        let Some((_, tile)) = self.find_tile(tile_id) else {
            return ClickOutcome::Noop;
        };
        let key = self.candidates[tile.cand].preview_key.clone();
        self.selected = Some(tile_id);
        self.spotlight = Some(tile_id);
        self.preview_due = None;
        self.events.push(DiscoveryEvent::Preview(key.clone()));
        ClickOutcome::Selected(key)
    }

    /// Notes that a tile's artwork texture is ready, starting its fade-in.
    pub fn mark_image_ready(&mut self, tile_id: u64, t: f64) {
        if let Some(tile) = self.find_tile_mut(tile_id)
            && tile.image_ready_at.is_none()
        {
            tile.image_ready_at = Some(t);
        }
    }

    // ─── Geometry ───

    /// Painted rectangles of every card that intersects the canvas, in paint
    /// order (plain cards, then by focus, the selected card last).
    pub fn visible_tiles(&self, out: &mut Vec<TileRect>) {
        out.clear();
        let Some(m) = self.metrics else {
            return;
        };
        // Even pixel targets so cards land 100% centred, while stepping by
        // 1 px increments during motion for twice the smoothness.
        let hover_dw = (m.card_w * (AMBIENT_SCALE - 1.0) * 0.5).round() * 2.0;
        let hover_dh = (m.card_h * (AMBIENT_SCALE - 1.0) * 0.5).round() * 2.0;
        let sel_dw = (m.card_w * (SELECTED_SCALE - 1.0) * 0.5).round() * 2.0;
        let sel_dh = (m.card_h * (SELECTED_SCALE - 1.0) * 0.5).round() * 2.0;
        for (r, row) in self.rows.iter().enumerate() {
            let y0 = m.row_top(r);
            for tile in &row.tiles {
                let x0 = self.tile_x(&m, r, tile);
                if x0 + m.card_w * 1.1 <= 0.0 || x0 - m.card_w * 0.1 >= m.canvas_w {
                    continue;
                }
                let selected = self.selected == Some(tile.id);
                let focus = tile.focus.value.clamp(0.0, 1.0);
                let sel = tile.select.value.clamp(0.0, 1.0);
                let fg = tile.focus_geo.value.clamp(0.0, 1.0);
                let sg = tile.select_geo.value.clamp(0.0, 1.0);
                let dw = (hover_dw * fg + (sel_dw - hover_dw) * sg).round();
                let dh = (hover_dh * fg + (sel_dh - hover_dh) * sg).round();
                let left = (dw * 0.5).floor();
                let top = (dh * 0.5).floor();
                out.push(TileRect {
                    id: tile.id,
                    cand: tile.cand,
                    x: x0 - left,
                    y: y0 - top,
                    w: m.card_w + dw,
                    h: m.card_h + dh,
                    focus,
                    select: sel,
                    selected,
                    image_ready_at: tile.image_ready_at,
                });
            }
        }
        out.sort_by(|a, b| {
            a.selected
                .cmp(&b.selected)
                .then_with(|| a.focus.total_cmp(&b.focus))
        });
    }

    /// Off-screen tiles whose artwork isn't on the GPU yet, nearest to the
    /// entering edge first, to warm their textures before they scroll in.
    pub fn offscreen_unwarmed(&self, out: &mut Vec<(u64, usize)>) {
        out.clear();
        let Some(m) = self.metrics else {
            return;
        };
        let mut scored: Vec<(f32, u64, usize)> = Vec::new();
        for (r, row) in self.rows.iter().enumerate() {
            for tile in row.tiles.iter().filter(|t| t.image_ready_at.is_none()) {
                let x = self.tile_x(&m, r, tile);
                let distance = if x + m.card_w <= 0.0 {
                    -(x + m.card_w)
                } else if x >= m.canvas_w {
                    x - m.canvas_w
                } else {
                    continue;
                };
                scored.push((distance, tile.id, tile.cand));
            }
        }
        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.extend(scored.into_iter().map(|(_, id, cand)| (id, cand)));
    }

    pub fn image_alpha_at(ready_at: Option<f64>, t: f64) -> f32 {
        ready_at.map_or(0.0, |at| {
            let elapsed = t - at;
            if elapsed >= IMAGE_FADE_S {
                return 1.0;
            }
            let p = (elapsed / IMAGE_FADE_S).clamp(0.0, 1.0) as f32;
            p * p * (3.0 - 2.0 * p)
        })
    }

    // ─── Spotlight ───

    /// Whether the spotlit card is fully in view and not about to leave.
    fn spotlight_comfortable(&self, m: CarouselMetrics) -> bool {
        let Some((r, tile)) = self.spotlight.and_then(|id| self.find_tile(id)) else {
            return false;
        };
        let x = self.tile_x(&m, r, tile);
        if self.rows[r].dir > 0.0 {
            x >= 0.0 && x + m.card_w <= m.canvas_w - m.fade_w * 0.5
        } else {
            x >= m.fade_w * 0.5 && x + m.card_w <= m.canvas_w
        }
    }

    /// Spotlights a fully visible card that just came in, preferring another
    /// row than before, and previews it unless the user is hovering or has
    /// selected a card.
    fn pick_spotlight(&mut self, m: CarouselMetrics, t: f64) {
        let prev_row = self.spotlight.and_then(|id| self.find_tile(id).map(|(r, _)| r));
        // (row, id, fully visible, on the entering half)
        type Card = (usize, u64, bool, bool);
        let mut cards: Vec<Card> = Vec::new();
        for (r, row) in self.rows.iter().enumerate() {
            for tile in &row.tiles {
                let x = self.tile_x(&m, r, tile);
                if x + m.card_w <= 0.0 || x >= m.canvas_w {
                    continue;
                }
                let full = x >= m.fade_w && x + m.card_w <= m.canvas_w - m.fade_w;
                let centre = x + m.card_w / 2.0;
                let entering = if row.dir > 0.0 {
                    centre < m.canvas_w * 0.55
                } else {
                    centre > m.canvas_w * 0.45
                };
                cards.push((r, tile.id, full, entering));
            }
        }
        let tiers: [&dyn Fn(&Card) -> bool; 4] = [
            &|c| c.2 && c.3 && prev_row != Some(c.0),
            &|c| c.2 && prev_row != Some(c.0),
            &|c| c.2,
            &|_| true,
        ];
        let Some(pool) = tiers
            .iter()
            .map(|keep| cards.iter().filter(|c| keep(c)).collect::<Vec<_>>())
            .find(|pool| !pool.is_empty())
        else {
            self.spotlight_until = t + 0.5;
            return;
        };
        let pick = pool[(self.rng.next_u64() as usize) % pool.len()].1;
        self.spotlight = Some(pick);
        self.spotlight_until = t + SPOTLIGHT_S;
        if self.selected.is_none()
            && self.hovered.is_none()
            && let Some((_, tile)) = self.find_tile(pick)
        {
            let key = self.candidates[tile.cand].preview_key.clone();
            self.events.push(DiscoveryEvent::Preview(key));
        }
    }

    // ─── Deck ───

    fn present_candidates(&self) -> HashSet<usize> {
        self.rows
            .iter()
            .flat_map(|r| r.tiles.iter().map(|t| t.cand))
            .collect()
    }

    fn spawn_tile(&mut self, row: usize, slot: i32, present: &mut HashSet<usize>) {
        let Some(cand) = self.draw_candidate(present) else {
            return;
        };
        present.insert(cand);
        let id = self.next_tile_id;
        self.next_tile_id = self.next_tile_id.wrapping_add(1).max(1);
        self.request_thumb(cand);
        self.rows[row].tiles.push(DiscoveryTile {
            id,
            cand,
            slot,
            focus: Tween::default(),
            focus_geo: Tween::default(),
            select: Tween::default(),
            select_geo: Tween::default(),
            image_ready_at: None,
        });
    }

    fn request_thumb(&mut self, cand: usize) {
        let c = &mut self.candidates[cand];
        if c.thumb.is_some() || c.thumb_failed || c.thumb_requested {
            return;
        }
        if let Some(src) = &c.source_image_path {
            c.thumb_requested = true;
            self.thumb_requests.push((c.preview_key.clone(), src.clone()));
        }
    }

    fn draw_candidate(&mut self, present: &HashSet<usize>) -> Option<usize> {
        if self.candidates.is_empty() {
            return None;
        }
        for _ in 0..self.candidates.len() {
            if self.deck_cursor >= self.deck.len() {
                self.refill_deck();
            }
            let idx = self.deck[self.deck_cursor];
            self.deck_cursor += 1;
            if !present.contains(&idx) {
                return Some(idx);
            }
        }
        // Fewer mods than slots: allow repeats rather than leaving holes.
        if self.deck_cursor >= self.deck.len() {
            self.refill_deck();
        }
        let idx = self.deck[self.deck_cursor];
        self.deck_cursor += 1;
        Some(idx)
    }

    fn refill_deck(&mut self) {
        self.deck = (0..self.candidates.len()).collect();
        for i in (1..self.deck.len()).rev() {
            let j = (self.rng.next_u64() as usize) % (i + 1);
            self.deck.swap(i, j);
        }
        self.deck_cursor = 0;
    }
}

/// Builds the curated pool from the active mods: curious mods with artwork
/// first, then a sprinkling of thumbnailed libraries, then thumb-less mods only
/// when the pool is tiny.
pub fn build_candidates(
    active: &[ActiveModItem],
    local_index: &LocalModIndex,
    thumbnails_dir: &Path,
) -> Vec<DiscoveryCandidate> {
    let mut primary = Vec::new();
    let mut secondary_with_thumb = Vec::new();
    let mut fallback_no_thumb = Vec::new();

    for item in active {
        if matches!(item.source, ModSource::Dlc | ModSource::Missing) {
            continue;
        }
        let local = local_index.by_package_id.get(&item.package_id);
        let cached_thumb = item
            .workshop_id
            .map(|wid| thumbnails_dir.join(format!("{wid}.img")))
            .filter(|p| p.is_file());
        let local_thumb = local.and_then(|l| l.preview_image_path.clone());
        let source_image_path = local_thumb.or(cached_thumb);
        let has_thumb = source_image_path.is_some();
        let curious = !is_deprioritized_library(&item.package_id, &item.title);

        let cand = DiscoveryCandidate::new(
            item.preview_key.clone(),
            item.title.clone(),
            item.author.clone(),
            source_image_path,
        );
        if has_thumb && curious {
            primary.push(cand);
        } else if has_thumb {
            secondary_with_thumb.push(cand);
        } else if curious {
            fallback_no_thumb.push(cand);
        }
    }

    let mut pool = primary;
    if pool.len() < 32 {
        pool.extend(secondary_with_thumb);
    } else {
        let extra = (secondary_with_thumb.len() / 10).min(12);
        pool.extend(secondary_with_thumb.into_iter().take(extra));
    }
    if pool.len() < 12 {
        pool.extend(fallback_no_thumb);
    }
    pool
}

/// Fingerprint of the active mod list so the pool is rebuilt only on changes.
pub fn fingerprint_active(active: &[ActiveModItem]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    active.len().hash(&mut h);
    for a in active {
        a.preview_key.hash(&mut h);
    }
    h.finish()
}

fn is_deprioritized_library(package_id: &str, title: &str) -> bool {
    let pkg = package_id.to_ascii_lowercase();
    if DEPRIORITIZED_PACKAGE_SUBSTRINGS
        .iter()
        .any(|needle| pkg.contains(needle))
    {
        return true;
    }
    let t = title.to_ascii_lowercase();
    t.ends_with(" framework")
        || t.ends_with(" library")
        || t.ends_with(" lib")
        || t.starts_with("[patch]")
        || t.contains("compatibility patch")
}

/// CSS-style cubic Bézier timing curve through (0,0) and (1,1).
#[derive(Debug, Clone, Copy)]
struct CubicBezier {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl CubicBezier {
    const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    fn sample(a1: f32, a2: f32, s: f32) -> f32 {
        let inv = 1.0 - s;
        3.0 * inv * inv * s * a1 + 3.0 * inv * s * s * a2 + s * s * s
    }

    fn slope(a1: f32, a2: f32, s: f32) -> f32 {
        let inv = 1.0 - s;
        3.0 * inv * inv * a1 + 6.0 * inv * s * (a2 - a1) + 3.0 * s * s * (1.0 - a2)
    }

    fn ease(&self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        // Newton's method on x(s) = x, falling back to bisection.
        let mut s = x;
        for _ in 0..8 {
            let err = Self::sample(self.x1, self.x2, s) - x;
            if err.abs() < 1e-5 {
                return Self::sample(self.y1, self.y2, s);
            }
            let d = Self::slope(self.x1, self.x2, s);
            if d.abs() < 1e-6 {
                break;
            }
            s = (s - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        s = x;
        for _ in 0..24 {
            let xs = Self::sample(self.x1, self.x2, s);
            if (xs - x).abs() < 1e-5 {
                break;
            }
            if xs < x {
                lo = s;
            } else {
                hi = s;
            }
            s = (lo + hi) * 0.5;
        }
        Self::sample(self.y1, self.y2, s)
    }
}

fn default_entropy_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let stack_addr = (&nanos as *const u64) as u64;
    nanos ^ stack_addr.rotate_left(17) ^ 0xa076_1d64_78bd_642f
}

/// Tiny deterministic SplitMix64 PRNG (zero extra crate dependencies).
#[derive(Debug, Clone)]
struct Rng64 {
    state: u64,
}

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candidates(n: usize) -> Vec<DiscoveryCandidate> {
        (0..n)
            .map(|i| {
                DiscoveryCandidate::new(
                    format!("ws:{}", 1000 + i),
                    format!("Curious Mod {i}"),
                    "Author".into(),
                    Some(PathBuf::from(format!("/tmp/m{i}.png"))),
                )
            })
            .collect()
    }

    fn state(w: f32, h: f32, n: usize) -> DiscoveryState {
        let mut st = DiscoveryState::new_with_seed(42);
        st.set_viewport(w, h, 0.0);
        st.set_candidates(sample_candidates(n), 0.0);
        st
    }

    fn run(st: &mut DiscoveryState, from: f64, to: f64) {
        let mut t = from;
        while t < to {
            t += 1.0 / 120.0;
            st.advance(t);
        }
    }

    fn travel(st: &DiscoveryState, r: usize) -> f64 {
        st.rows[r].travel(st.metrics.unwrap().stride)
    }

    /// A card of row `r` sitting near the middle of the canvas.
    fn middle_tile(st: &DiscoveryState, r: usize) -> u64 {
        let m = st.metrics.unwrap();
        st.rows[r]
            .tiles
            .iter()
            .min_by(|a, b| {
                let da = (st.tile_x(&m, r, a) + m.card_w / 2.0 - m.canvas_w / 2.0).abs();
                let db = (st.tile_x(&m, r, b) + m.card_w / 2.0 - m.canvas_w / 2.0).abs();
                da.total_cmp(&db)
            })
            .unwrap()
            .id
    }

    #[test]
    fn metrics_are_whole_pixels_and_adapt_rows() {
        for (w, h, rows) in [
            (3200.0, 1800.0, 4),
            (1540.0, 880.0, 4),
            (920.0, 560.0, 3),
            (680.0, 400.0, 2),
            (500.0, 260.0, 1),
            (1280.0, 560.0, 3),
        ] {
            let m = CarouselMetrics::compute(w, h);
            assert_eq!(m.rows, rows, "{w}x{h}");
            for v in [m.card_w, m.card_h, m.gap_x, m.stride, m.side, m.top, m.fade_w] {
                assert_eq!(v, v.round(), "{w}x{h}: {v} is fractional");
            }
            for r in 0..m.rows {
                assert_eq!(m.row_x0(r), m.row_x0(r).round());
                let mid = m.row_top(r) + m.card_h / 2.0;
                assert_eq!(m.row_at(mid), Some(r));
            }
            let total_h = m.rows as f32 * (m.card_h + m.gap_y) - m.gap_y;
            assert!(total_h <= m.canvas_h, "{w}x{h}: rows overflow");
        }
    }

    #[test]
    fn rows_keep_moving_in_alternating_directions() {
        let mut st = state(1400.0, 760.0, 300);
        let stride = f64::from(st.metrics.unwrap().stride);
        let start: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        let mut still = vec![0usize; st.rows.len()];
        let mut prev = start.clone();
        let mut samples = 0;
        let mut t = 1.0;
        run(&mut st, 0.0, t);
        while t < 15.0 {
            t += 1.0 / 120.0;
            st.advance(t);
            samples += 1;
            for r in 0..st.rows.len() {
                let now = travel(&st, r);
                if (now - prev[r]).abs() < 1e-3 {
                    still[r] += 1;
                }
                prev[r] = now;
            }
        }
        for r in 0..st.rows.len() {
            let moved = travel(&st, r) - start[r];
            let dir = if r % 2 == 0 { 1.0 } else { -1.0 };
            assert!(moved * dir > stride * 3.0, "row {r} moved {moved}");
            let idle = still[r] as f64 / samples as f64;
            assert!(idle < 0.55, "row {r} stood still {:.0}% of the time", idle * 100.0);
        }
        // Rows keep their own rhythm instead of stepping in lockstep.
        let ends: Vec<Option<f64>> = st.rows.iter().map(|r| r.seg.map(|s| s.end())).collect();
        assert!(ends.windows(2).any(|w| w[0] != w[1]), "{ends:?}");
    }

    #[test]
    fn hovering_a_card_stops_only_its_row() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 2.0);
        let tile = middle_tile(&st, 1);
        st.hover(Some(tile), 2.0);
        let settled_t = 2.0 + STOP_MAX_S + 0.05;
        run(&mut st, 2.0, settled_t);
        let held = travel(&st, 1);
        let others: Vec<f64> = [0, 2, 3].iter().map(|&r| travel(&st, r)).collect();
        run(&mut st, settled_t, 8.0);
        assert_eq!(travel(&st, 1), held, "the hovered row must hold still");
        for (i, &r) in [0, 2, 3].iter().enumerate() {
            assert!((travel(&st, r) - others[i]).abs() > 100.0, "row {r} stopped too");
        }
        assert!(st.find_tile(tile).is_some(), "the hovered card stays");
        assert!(st.take_events().iter().any(|e| matches!(e, DiscoveryEvent::Preview(_))));

        // Leaving the card into empty space unfocuses it and resumes the row
        // after the grace period (empty space behaves like no card).
        st.hover(None, 8.0);
        assert_eq!(st.active_focus_tile_id(), None);
        run(&mut st, 8.0, 8.0 + RESUME_S - 0.05);
        assert_eq!(travel(&st, 1), held, "resumed before the grace period");
        run(&mut st, 8.0 + RESUME_S - 0.05, 10.5);
        assert!(travel(&st, 1) < held, "row 1 moves left again");
    }

    #[test]
    fn selection_stops_every_row_and_draws_no_frames() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.5);
        let tile = middle_tile(&st, 2);
        assert!(matches!(st.handle_click(Some(tile)), ClickOutcome::Selected(_)));
        run(&mut st, 1.5, 3.0);
        let held: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, 3.0, 20.0);
        for (r, h) in held.iter().enumerate() {
            assert_eq!(travel(&st, r), *h, "row {r} moved while a card was selected");
        }
        assert!(st.dim.value > 0.99);
        assert!(!st.needs_frames(20.0));
        assert_eq!(st.next_deadline(), None);

        assert_eq!(st.handle_click(None), ClickOutcome::Unselected);
        run(&mut st, 20.0, 22.0);
        assert!((0..st.rows.len()).all(|r| travel(&st, r) != held[r]));
    }

    #[test]
    fn suspension_stops_every_row() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.5);
        st.suspended = true;
        run(&mut st, 1.5, 2.0);
        assert!(!st.needs_frames(2.0) || st.rows.iter().all(|r| !r.is_moving()));
        let held: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, 2.0, 10.0);
        assert!((0..st.rows.len()).all(|r| travel(&st, r) == held[r]));
        assert!(!st.needs_frames(10.0));
    }

    #[test]
    fn no_duplicate_mods_on_screen() {
        let mut st = state(1540.0, 880.0, 400);
        let mut rects = Vec::new();
        let mut t = 0.0;
        for _ in 0..60 {
            run(&mut st, t, t + 0.5);
            t += 0.5;
            let mut seen = HashSet::new();
            for tile in st.rows.iter().flat_map(|r| r.tiles.iter()) {
                assert!(seen.insert(tile.cand), "duplicate mod in the rows");
            }
            st.visible_tiles(&mut rects);
            let m = st.metrics.unwrap();
            // The canvas stays covered edge to edge in every row.
            for r in 0..m.rows {
                let y = m.row_top(r) + 1.0;
                for x in [1.0, m.canvas_w / 2.0, m.canvas_w - 2.0] {
                    let covered = rects.iter().any(|rc| {
                        rc.y <= y && y < rc.y + rc.h && rc.x <= x && x < rc.x + rc.w + m.gap_x
                    });
                    assert!(covered, "row {r} has a hole at x={x}");
                }
            }
        }
    }

    #[test]
    fn preview_follows_the_lifted_card() {
        let mut st = state(1200.0, 620.0, 120);
        let _ = st.take_events();
        let a = middle_tile(&st, 0);
        let b = middle_tile(&st, 1);
        let key = |st: &DiscoveryState, id| {
            let (_, t) = st.find_tile(id).unwrap();
            DiscoveryEvent::Preview(st.candidates[t.cand].preview_key.clone())
        };

        // Passing from card A into the gap unfocuses A cleanly before entering B.
        st.hover(Some(a), 0.1);
        run(&mut st, 0.1, 0.35);
        assert_eq!(st.active_focus_tile_id(), Some(a));
        assert_eq!(st.take_events(), vec![key(&st, a)]);

        st.hover(None, 0.35);
        assert_eq!(st.active_focus_tile_id(), None);
        run(&mut st, 0.35, 0.6);
        let (_, tile_a) = st.find_tile(a).unwrap();
        assert_eq!(tile_a.focus.value, 0.0, "card A should unfocus in the gap");

        // Unselecting by clicking another card hands it the focus and preview.
        st.handle_click(Some(a));
        let _ = st.take_events();
        st.hover(Some(b), 0.7);
        assert_eq!(st.handle_click(Some(b)), ClickOutcome::Unselected);
        run(&mut st, 0.7, 1.0);
        assert_eq!(st.active_focus_tile_id(), Some(b));
        assert_eq!(st.take_events(), vec![key(&st, b)]);
    }

    #[test]
    fn spotlight_rotates_and_previews() {
        let mut st = state(1400.0, 760.0, 300);
        let first = st.spotlight;
        assert!(first.is_some());
        assert_eq!(st.take_events().len(), 1);
        run(&mut st, 0.0, SPOTLIGHT_S * 3.0);
        assert_ne!(st.spotlight, first);
        assert!(st.take_events().len() >= 3);
    }

    #[test]
    fn two_click_switching() {
        let mut st = state(1200.0, 620.0, 120);
        let a = middle_tile(&st, 0);
        let b = middle_tile(&st, 1);
        assert!(matches!(st.handle_click(Some(a)), ClickOutcome::Selected(_)));
        assert_eq!(st.handle_click(Some(b)), ClickOutcome::Unselected);
        assert_eq!(st.selected, None);
        assert!(matches!(st.handle_click(Some(b)), ClickOutcome::Selected(_)));
        assert_eq!(st.selected, Some(b));
    }

    #[test]
    fn drag_scrubs_single_row_then_throw_coasts_to_a_card() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.2);
        let stride = f64::from(st.metrics.unwrap().stride);
        let dragged_row = 1;
        let pressed = middle_tile(&st, dragged_row);

        // Empty space between cards cannot be dragged or clicked to select.
        st.pointer_down(900.0, None, 1.2);
        assert!(!st.pointer_move(820.0, 1.25));
        assert_eq!(st.pointer_up(1.25), ClickOutcome::Noop);

        // Pressing a card drags only its row.
        st.pointer_down(900.0, Some(pressed), 1.25);
        assert!(!st.pointer_move(903.0, 1.26), "below the drag threshold");
        assert!(st.pointer_move(890.0, 1.27));
        let base: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        assert!(st.pointer_move(890.0 - 500.0, 1.4));
        assert!(
            (travel(&st, dragged_row) - base[dragged_row] + 500.0).abs() < 1e-2,
            "dragged row not scrubbed"
        );
        for (r, b) in base.iter().enumerate() {
            if r != dragged_row {
                assert!(
                    (travel(&st, r) - b).abs() < 1e-2,
                    "undragged row {r} should not move during pointer_move"
                );
            }
        }
        st.pointer_move(890.0 - 560.0, 1.42);
        assert_eq!(st.pointer_up(1.42), ClickOutcome::Noop);
        assert!(st.rows[dragged_row].is_moving());
        let at_release = travel(&st, dragged_row);

        // The dragged row coasts on leftwards and lands on a card boundary.
        let mut t = 1.42;
        let mut landed_at = None;
        while landed_at.is_none() && t < 3.0 {
            t += 1.0 / 120.0;
            st.advance(t);
            if !st.rows[dragged_row].is_moving() {
                landed_at = Some(travel(&st, dragged_row));
            }
        }
        let now = landed_at.expect("dragged row never landed");
        assert!(now < at_release - 50.0, "dragged row did not coast with the throw");
        let off = now.rem_euclid(stride);
        assert!(off < 0.5 || stride - off < 0.5, "dragged row landed between cards");

        // Then every row carries on in its own direction.
        let landed: Vec<f64> = (0..st.rows.len()).map(|r| travel(&st, r)).collect();
        run(&mut st, t, t + 4.0);
        for (r, l) in landed.iter().enumerate() {
            let dir = if r % 2 == 0 { 1.0 } else { -1.0 };
            assert!((travel(&st, r) - l) * dir > stride, "row {r} did not resume");
        }
    }

    #[test]
    fn cards_grow_symmetrically_by_whole_pixels() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.7);
        let id = middle_tile(&st, 0);
        st.handle_click(Some(id));
        run(&mut st, 1.7, 3.0);
        let mut rects = Vec::new();
        st.visible_tiles(&mut rects);
        let sel = rects.last().unwrap();
        assert!(sel.selected);
        let m = st.metrics.unwrap();
        let (r, tile) = st.find_tile(id).unwrap();
        let base_x = st.tile_x(&m, r, tile);
        assert_eq!(base_x - sel.x, (sel.w - m.card_w) / 2.0);
        assert!(sel.w > m.card_w);
        for r in &rects {
            assert_eq!(r.x, r.x.round());
            assert_eq!(r.w, r.w.round());
        }
    }

    #[test]
    fn focus_and_select_expand_without_late_tail_jump() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.0);
        let id = middle_tile(&st, 0);
        st.hover(Some(id), 1.0);

        let mut rects = Vec::new();
        let mut widths = Vec::new();
        let mut t = 1.0;
        for _ in 0..24 {
            t += 1.0 / 60.0;
            st.advance(t);
            st.visible_tiles(&mut rects);
            let w = rects.iter().find(|r| r.id == id).unwrap().w;
            widths.push(w);
        }
        // Once the card stops growing on 60fps ticks, it must never jump again.
        let mut stopped = false;
        for pair in widths.windows(2) {
            assert!(pair[1] >= pair[0], "hover width should be monotonic");
            if pair[1] == pair[0] {
                stopped = true;
            } else {
                assert!(
                    !stopped,
                    "late rounding jump detected after plateau: {widths:?}"
                );
            }
        }
    }

    #[test]
    fn reduced_motion_jumps_and_sleeps_between_steps() {
        let mut st = state(1400.0, 760.0, 300);
        st.motion_scale = 0.0;
        run(&mut st, 0.0, 2.0);
        assert!(st.rows.iter().all(|r| !r.is_moving()));
        let deadline = st.next_deadline().unwrap();
        assert!(deadline > 2.0);
        for r in 0..st.rows.len() {
            let s = f64::from(st.rows[r].scroll);
            let stride = f64::from(st.metrics.unwrap().stride);
            let off = s.rem_euclid(stride);
            assert!(off < 0.5 || stride - off < 0.5);
        }
    }

    #[test]
    fn resize_keeps_cards_and_covers_the_new_width() {
        let mut st = state(1400.0, 760.0, 300);
        run(&mut st, 0.0, 1.0);
        let ids: HashSet<u64> = st.rows[0].tiles.iter().map(|t| t.id).collect();
        st.set_viewport(1420.0, 760.0, 1.0);
        let still = st.rows[0].tiles.iter().filter(|t| ids.contains(&t.id)).count();
        assert!(still >= ids.len() - 2);
        st.set_viewport(2000.0, 760.0, 1.0);
        run(&mut st, 1.0, 1.1);
        let mut rects = Vec::new();
        st.visible_tiles(&mut rects);
        let m = st.metrics.unwrap();
        assert!(rects.iter().any(|r| r.x + r.w >= m.canvas_w - m.stride));
    }

    #[test]
    fn bezier_is_monotonic_and_pinned() {
        let mut prev = 0.0;
        for i in 0..=100 {
            let v = STEP_CURVE.ease(i as f32 / 100.0);
            assert!(v + 1e-4 >= prev, "not monotonic at {i}");
            prev = v;
        }
        assert_eq!(STEP_CURVE.ease(0.0), 0.0);
        assert_eq!(STEP_CURVE.ease(1.0), 1.0);
    }
}
