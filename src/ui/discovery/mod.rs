//! Mod Discovery carousel shown in Delta when there are no pending additions or
//! removals, plus the "Everything is up to date" message above it.
//!
//! The carousel is its own view ([`DiscoveryCarousel`]) painted by a single
//! canvas: no per-card elements, layout or listeners. It draws frames while a
//! row moves or a spring or fade runs; when every row is held (a selection, a
//! modal, an inactive window) it sleeps until a timer, a thumbnail or the
//! pointer wakes it.

mod host;
mod model;
mod paint;
mod thumbs;

pub use model::{DiscoveryEvent, build_candidates, fingerprint_active};
pub(crate) use thumbs::{
    DiscoveryImageCache, ThumbJob, ThumbQueue, ThumbTarget, new_discovery_image_cache,
    prune_thumb_cache, spawn_thumb_pool,
};

use crate::ui::theme::{Round, icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use model::{DiscoveryState, HEADER_H, TileRect};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Tiles are painted by hand, layer by layer, with the same concentric radii
/// as any other rounded frame (see `theme::Round`).
const TILE: Round = Round::PANEL;
const TITLE_SIZE: f32 = 12.0;
const AUTHOR_SIZE: f32 = 10.5;
const TEXT_PAD_X: f32 = 10.0;
/// Off-screen textures uploaded per frame ahead of cards scrolling in.
/// One per frame keeps synchronous GPU texture upload latency minimal while
/// still warming up to 60 cards/s.
const WARM_PER_FRAME: usize = 1;

/// Truncated card labels and cached shaped text lines so steady cards never
/// re-run HarfBuzz font shaping on animation frames.
pub(super) struct TileText {
    pub(super) width: f32,
    pub(super) title: SharedString,
    pub(super) author: SharedString,
    pub(super) title_line: Option<(u8, ShapedLine)>,
    pub(super) author_line: Option<(u8, ShapedLine)>,
}

pub struct DiscoveryCarousel {
    state: DiscoveryState,
    epoch: Instant,
    image_cache: Entity<DiscoveryImageCache>,
    thumb_tx: ThumbQueue,
    thumb_dir: PathBuf,
    /// Card rectangles from the last paint, for hit-testing pointer events.
    rects: Vec<TileRect>,
    /// Reusable buffer of resolved GPU images for the current frame's visible cards.
    frame_images: Vec<Option<std::sync::Arc<RenderImage>>>,
    origin: Point<Pixels>,
    texts: HashMap<u64, TileText>,
    /// Active mods counted in the message above the cards.
    active_count: usize,
    warm: Vec<(u64, usize)>,
    wake: Option<(f64, Task<()>)>,
    flush_scheduled: bool,
    /// GPUI keeps the last pointer position after it leaves the window, so
    /// track leaving explicitly to stop treating a card as hovered.
    pointer_outside: bool,
}

impl EventEmitter<DiscoveryEvent> for DiscoveryCarousel {}

impl DiscoveryCarousel {
    pub(crate) fn new(
        thumb_tx: ThumbQueue,
        thumb_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: DiscoveryState::default(),
            epoch: Instant::now(),
            image_cache: new_discovery_image_cache(cx),
            thumb_tx,
            thumb_dir,
            rects: Vec::new(),
            frame_images: Vec::new(),
            origin: Point::default(),
            texts: HashMap::new(),
            active_count: 0,
            warm: Vec::new(),
            wake: None,
            flush_scheduled: false,
            pointer_outside: false,
        }
    }

    pub(super) fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    pub fn has_selection(&self) -> bool {
        self.state.selected.is_some()
    }

    /// Replaces the pool when the active mods changed. Returns whether it did.
    pub(crate) fn set_pool(
        &mut self,
        fingerprint: u64,
        candidates: Vec<model::DiscoveryCandidate>,
        active_count: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_count != active_count {
            self.active_count = active_count;
            cx.notify();
        }
        let t = self.now();
        let rebuilt = self.state.set_pool(fingerprint, candidates, t);
        if rebuilt {
            self.texts.clear();
            self.send_thumb_requests();
            cx.notify();
        }
        rebuilt
    }

    pub(crate) fn thumb_ready(&mut self, key: &str, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.state.thumb_ready(key, path);
        cx.notify();
    }

    /// Escape: drops the selection.
    pub(crate) fn unselect(&mut self, cx: &mut Context<Self>) {
        if self.state.selected.is_some() {
            self.state.handle_click(None);
            cx.notify();
        }
    }

    pub(crate) fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        if self.state.is_pressed() {
            let t = self.now();
            self.state.cancel_drag(t);
            cx.notify();
        }
    }

    /// The carousel became visible again (tab switch, modal closed).
    pub(crate) fn on_shown(&mut self, cx: &mut Context<Self>) {
        let t = self.now();
        self.state.on_shown(t);
        cx.notify();
    }

    /// Holds the rest timer while a modal covers the carousel.
    pub(crate) fn set_suspended(&mut self, suspended: bool) {
        self.state.suspended = suspended;
    }

    pub(super) fn send_thumb_requests(&mut self) {
        for (key, src) in self.state.take_thumb_requests() {
            let _ = self.thumb_tx.enqueue(ThumbJob {
                target: ThumbTarget::Carousel(key),
                source_path: src,
                cache_dir: self.thumb_dir.clone(),
            });
        }
    }

    /// Hands model events to the app after the current frame (never mid-draw).
    pub(super) fn flush_events(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.state.has_events() || self.flush_scheduled {
            return;
        }
        self.flush_scheduled = true;
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.flush_scheduled = false;
                for ev in this.state.take_events() {
                    cx.emit(ev);
                }
            });
        });
    }

    pub(super) fn emit_now(&mut self, cx: &mut Context<Self>) {
        for ev in self.state.take_events() {
            cx.emit(ev);
        }
    }

    /// Requests the next vsync frame while something moves; otherwise sleeps
    /// until the model's next deadline.
    pub(super) fn schedule(&mut self, t: f64, window: &Window, cx: &mut Context<Self>) {
        self.send_thumb_requests();
        self.flush_events(window, cx);
        if self.state.needs_frames(t) {
            self.wake = None;
            window.request_animation_frame();
            return;
        }
        let Some(deadline) = self.state.next_deadline() else {
            self.wake = None;
            return;
        };
        if self
            .wake
            .as_ref()
            .is_some_and(|(d, _)| (d - deadline).abs() < 1e-3)
        {
            return;
        }
        let delay = Duration::from_secs_f64((deadline - t).max(0.0) + 0.004);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.wake = None;
                cx.notify();
            });
        });
        self.wake = Some((deadline, task));
    }

    pub(super) fn hit(&self, pos: Point<Pixels>) -> Option<u64> {
        let x = f32::from(pos.x - self.origin.x);
        let y = f32::from(pos.y - self.origin.y);
        self.rects
            .iter()
            .rev()
            .find(|r| r.contains(x, y))
            .map(|r| r.id)
    }

    /// The card and the row band under a window position.
    pub(super) fn pointer_target(&self, pos: Point<Pixels>) -> (Option<u64>, Option<usize>) {
        let y = f32::from(pos.y - self.origin.y);
        let row = self.state.metrics.and_then(|m| m.row_at(y));
        (self.hit(pos), row)
    }

    pub(super) fn prepaint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Hitbox {
        let w = f32::from(bounds.size.width).floor();
        let h = f32::from(bounds.size.height).floor();
        let changed = self
            .state
            .metrics
            .is_none_or(|m| m.canvas_w != w.max(240.0) || m.canvas_h != h.max(120.0));
        if changed {
            let t = self.now();
            let card_w = self.state.metrics.map(|m| m.card_w);
            self.state.set_viewport(w, h, t);
            if self.state.metrics.map(|m| m.card_w) != card_w {
                self.texts.clear();
            }
            self.schedule(t, window, cx);
        }
        self.origin = bounds.origin;
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    pub(super) fn paint(
        &mut self,
        bounds: Bounds<Pixels>,
        hitbox: Hitbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.now();
        let Some(m) = self.state.metrics else {
            return;
        };

        // The pointer can rest while cards move under it (or a glide lands).
        self.state.visible_tiles(&mut self.rects);
        if !self.state.is_pressed() {
            let (tile, row) = if !self.pointer_outside && hitbox.is_hovered(window) {
                self.pointer_target(window.mouse_position())
            } else {
                (None, None)
            };
            if self.state.pointer_at(tile, row, t) {
                self.state.visible_tiles(&mut self.rects);
            }
        }

        let p = palette();
        let dim = self.state.dim.value;
        let base_font = window.text_style().font();
        let title_font = Font {
            weight: FontWeight::MEDIUM,
            ..base_font.clone()
        };

        // Resolve all visible card textures in one cache update pass (zero
        // per-frame path hashing or repeated Entity::update overhead).
        let mut frame_images = std::mem::take(&mut self.frame_images);
        frame_images.clear();
        frame_images.reserve(self.rects.len());
        self.image_cache.update(cx, |cache, cx| {
            for r in &self.rects {
                let cand = self.state.candidate(r.cand);
                let img = cand.thumb.as_ref().and_then(|path| {
                    cache
                        .load_path(cand.thumb_key, path, window, cx)
                        .and_then(Result::ok)
                });
                frame_images.push(img);
            }
        });

        let mut rects = std::mem::take(&mut self.rects);
        for (r, img) in rects.iter_mut().zip(&frame_images) {
            if img.is_some() && r.image_ready_at.is_none() {
                self.state.mark_image_ready(r.id, t);
                r.image_ready_at = Some(t);
            }
        }

        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let paint_ctx = paint::TilePaintCtx {
                base_w: m.card_w,
                dim,
                t,
                base_font: &base_font,
                title_font: &title_font,
            };
            for (r, img) in rects.iter().zip(frame_images.drain(..)) {
                self.paint_tile(r, img, &paint_ctx, window, cx);
            }
            paint_side_fades(bounds, m.fade_w, p.canvas, window);
        });
        self.frame_images = frame_images;
        self.rects = rects;
        self.warm_offscreen(bounds, t, window, cx);

        if self.state.is_dragging() {
            window.set_cursor_style(CursorStyle::ClosedHand, &hitbox);
        } else if self.state.hovered.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, &hitbox);
        }

        if self.texts.len() > self.rects.len() * 3 + 64 {
            let live: std::collections::HashSet<u64> = self
                .state
                .rows
                .iter()
                .flat_map(|r| r.tiles.iter().map(|t| t.id))
                .collect();
            self.texts.retain(|id, _| live.contains(id));
        }

        self.register_listeners(hitbox, window, cx);
        self.schedule(t, window, cx);
    }

    pub(super) fn register_listeners(&self, hitbox: Hitbox, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        window.on_mouse_event({
            let weak = weak.clone();
            let hitbox = hitbox.clone();
            move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || ev.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let _ = weak.update(cx, |this, cx| {
                    let t = this.now();
                    let tile = this.hit(ev.position);
                    this.state.pointer_down(f32::from(ev.position.x), tile, t);
                    cx.notify();
                });
            }
        });
        window.on_mouse_event({
            let weak = weak.clone();
            move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = weak.update(cx, |this, cx| {
                    let t = this.now();
                    this.pointer_outside = false;
                    if this.state.is_pressed() {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.state.cancel_drag(t);
                            cx.notify();
                        } else if this.state.pointer_move(f32::from(ev.position.x), t) {
                            this.send_thumb_requests();
                            cx.notify();
                        }
                        return;
                    }
                    let (tile, row) = if hitbox.is_hovered(window) {
                        this.pointer_target(ev.position)
                    } else {
                        (None, None)
                    };
                    if this.state.pointer_at(tile, row, t) {
                        cx.notify();
                    }
                });
            }
        });
        window.on_mouse_event({
            let weak = weak.clone();
            move |_: &MouseExitEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = weak.update(cx, |this, cx| {
                    this.pointer_outside = true;
                    let t = this.now();
                    if this.state.pointer_at(None, None, t) {
                        cx.notify();
                    }
                });
            }
        });
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _window, cx| {
            if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                if !this.state.is_pressed() {
                    return;
                }
                let t = this.now();
                this.state.pointer_up(t);
                this.emit_now(cx);
                cx.notify();
            });
        });
    }

}

impl Render for DiscoveryCarousel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.now();
        self.state.motion_scale = if cx.reduce_motion() { 0.0 } else { 1.0 };
        self.state.advance(t);
        if self.state.metrics.is_none() {
            self.schedule(t, window, cx);
        }

        let prepaint_this = cx.entity();
        let paint_this = prepaint_this.clone();
        let cards = canvas(
            move |bounds, window, cx| {
                prepaint_this.update(cx, |this, cx| this.prepaint(bounds, window, cx))
            },
            move |bounds, hitbox, window, cx| {
                paint_this.update(cx, |this, cx| this.paint(bounds, hitbox, window, cx))
            },
        )
        .size_full();
        div()
            .relative()
            .size_full()
            .child(cards)
            .child(self.render_header())
    }
}

/// Height of the message block above the cards, and its gap to them.
const MESSAGE_H: f32 = 56.0;
const MESSAGE_GAP: f32 = 18.0;

impl DiscoveryCarousel {
    /// "Everything is up to date" and the active mod count, centred right
    /// above the first row of cards (placed from the last measured layout).
    fn render_header(&self) -> impl IntoElement {
        let p = palette();
        let cards_top = self.state.metrics.map_or(HEADER_H + 20.0, |m| m.top);
        let top = (cards_top - MESSAGE_H - MESSAGE_GAP).max(6.0);
        v_flex()
            .absolute()
            .left_0()
            .right_0()
            .top(px(top))
            .h(px(MESSAGE_H))
            .px_8()
            .items_center()
            .justify_center()
            .gap_1p5()
            .child(
                h_flex()
                    .max_w_full()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_none()
                            .size(px(28.))
                            .rounded_full()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface_raised)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(metal(icon::DELTA, px(14.))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .truncate()
                            .child("Everything is up to date"),
                    ),
            )
            .child(
                div()
                    .max_w_full()
                    .text_sm()
                    .text_color(p.text_muted)
                    .truncate()
                    .child(format!(
                        "{} active mods match the Progression pack",
                        self.active_count
                    )),
            )
    }
}

fn text_run(len: usize, font: Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn smoothstep(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let a = Rgba::from(a);
    let b = Rgba::from(b);
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

/// Edge fades over the side margins, blending cards into the canvas as they
/// glide in and out.
fn paint_side_fades(bounds: Bounds<Pixels>, fade_w: f32, canvas: Hsla, window: &mut Window) {
    let w = px(fade_w);
    let left = Bounds::new(bounds.origin, size(w, bounds.size.height));
    let right = Bounds::new(
        point(bounds.right() - w, bounds.origin.y),
        size(w, bounds.size.height),
    );
    for (rect, angle) in [(left, 90.), (right, 270.)] {
        window.paint_quad(fill(
            rect,
            linear_gradient(
                angle,
                linear_color_stop(canvas, 0.0),
                linear_color_stop(canvas.opacity(0.0), 1.0),
            ),
        ));
    }
}

