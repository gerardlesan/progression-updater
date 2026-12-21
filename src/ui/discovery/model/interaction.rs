use super::motion::{
    CarouselMetrics, ClickOutcome, Curve, DiscoveryEvent, DiscoveryTile, DragTracker, Segment,
    TileRect, Tween,
};
use super::{
    AMBIENT_SCALE, DRAG_THRESHOLD_PX, DiscoveryState, FLING_DECEL_PX_S2, FLING_MAX_PX_S,
    IMAGE_FADE_S, PREVIEW_DWELL_S, RESUME_S, SELECTED_SCALE, SPOTLIGHT_S,
};
use std::collections::HashSet;

impl DiscoveryState {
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
    pub(super) fn spotlight_comfortable(&self, m: CarouselMetrics) -> bool {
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
    pub(super) fn pick_spotlight(&mut self, m: CarouselMetrics, t: f64) {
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

    pub(super) fn present_candidates(&self) -> HashSet<usize> {
        self.rows
            .iter()
            .flat_map(|r| r.tiles.iter().map(|t| t.cand))
            .collect()
    }

    pub(super) fn spawn_tile(&mut self, row: usize, slot: i32, present: &mut HashSet<usize>) {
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

    pub(super) fn request_thumb(&mut self, cand: usize) {
        let c = &mut self.candidates[cand];
        if c.thumb.is_some() || c.thumb_failed || c.thumb_requested {
            return;
        }
        if let Some(src) = &c.source_image_path {
            c.thumb_requested = true;
            self.thumb_requests.push((c.preview_key.clone(), src.clone()));
        }
    }

    pub(super) fn draw_candidate(&mut self, present: &HashSet<usize>) -> Option<usize> {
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

    pub(super) fn refill_deck(&mut self) {
        self.deck = (0..self.candidates.len()).collect();
        for i in (1..self.deck.len()).rev() {
            let j = (self.rng.next_u64() as usize) % (i + 1);
            self.deck.swap(i, j);
        }
        self.deck_cursor = 0;
    }
}
