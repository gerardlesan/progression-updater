use super::{CARD_GAP_X, CARD_GAP_Y, HEADER_H, MAX_ROWS, ROW_PHASE, STEP_CURVE};

/// Finite-duration quadratic ease-out tween. Starts fast and lands cleanly at
/// its exact goal without an exponential tail that triggers late pixel jumps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    pub value: f32,
    pub(super) from: f32,
    pub(super) goal: f32,
    pub(super) progress: f32,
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
    pub(super) fn step(&mut self, goal: f32, duration: f32, dt: f32) {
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

    pub(super) fn is_settled(&self, goal: f32) -> bool {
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
pub(super) enum Curve {
    /// Eased in and out (a step from standstill to standstill).
    Step,
    /// Starts at full speed and decelerates evenly (a stop or a throw).
    Coast,
}

/// One timed move of a row's scroll.
#[derive(Debug, Clone, Copy)]
pub(super) struct Segment {
    pub(super) from: f32,
    pub(super) to: f32,
    pub(super) start: f64,
    pub(super) duration: f64,
    pub(super) curve: Curve,
    /// Pausing the row turns the move into a short stop.
    pub(super) interruptible: bool,
    /// Wait after the move before the next step.
    pub(super) then_wait: f64,
}

impl Segment {
    pub(super) fn end(&self) -> f64 {
        self.start + self.duration
    }

    pub(super) fn value_at(&self, t: f64) -> f32 {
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

    pub(super) fn velocity_at(&self, t: f64) -> f32 {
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
    pub(super) seg: Option<Segment>,
    /// When the next step starts (`None` while paused or moving).
    pub(super) next_at: Option<f64>,
    pub(super) drag_base: f32,
    /// Whole strides folded out of `scroll`.
    pub(super) shift: i64,
}

impl DiscoveryRow {
    pub(super) fn new(dir: f32) -> Self {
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
    pub(super) fn is_moving(&self) -> bool {
        self.seg.is_some()
    }

    /// Total distance travelled (px).
    #[cfg(test)]
    pub(super) fn travel(&self, stride: f32) -> f64 {
        self.shift as f64 * f64::from(stride) + f64::from(self.scroll)
    }

    /// Folds whole strides of `scroll` into the slots; positions don't change.
    pub(super) fn rebase(&mut self, stride: f32) {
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

    pub(super) fn rescale(&mut self, f: f32) {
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

    pub(super) fn same_grid(&self, other: &Self) -> bool {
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
pub(super) struct DragTracker {
    pub(super) start_x: f32,
    pub(super) last_x: f32,
    pub(super) last_t: f64,
    pub(super) moved: bool,
    pub(super) velocity: f32,
    pub(super) pressed_tile: Option<u64>,
    pub(super) row: Option<usize>,
}


