//! Mod Discovery carousel shown in Delta when there are no pending additions or
//! removals, plus the "Everything is up to date" message above it.
//!
//! The carousel is its own view ([`DiscoveryCarousel`]) painted by a single
//! canvas: no per-card elements, layout or listeners. It draws frames while a
//! row moves or a spring or fade runs; when every row is held (a selection, a
//! modal, an inactive window) it sleeps until a timer, a thumbnail or the
//! pointer wakes it.

mod model;
mod thumbs;

pub use model::{DiscoveryEvent, build_candidates, fingerprint_active};
pub(crate) use thumbs::{
    CarouselThumbJob, DiscoveryImageCache, ThumbTarget, prune_carousel_thumb_cache,
    spawn_carousel_thumb_pool,
};

use crate::ui::app::ProgressionApp;
use crate::ui::theme::{icon, metal, palette};
use async_channel::Sender;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use model::{DiscoveryState, HEADER_H, IMAGE_FADE_S, TileRect};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const CARD_RADIUS: f32 = 12.0;
const TITLE_SIZE: f32 = 12.0;
const AUTHOR_SIZE: f32 = 10.5;
const TEXT_PAD_X: f32 = 10.0;
/// Off-screen textures uploaded per frame ahead of cards scrolling in.
/// One per frame keeps synchronous GPU texture upload latency minimal while
/// still warming up to 60 cards/s.
const WARM_PER_FRAME: usize = 1;

/// Truncated card labels and cached shaped text lines so steady cards never
/// re-run HarfBuzz font shaping on animation frames.
struct TileText {
    width: f32,
    title: SharedString,
    author: SharedString,
    title_line: Option<(u8, ShapedLine)>,
    author_line: Option<(u8, ShapedLine)>,
}

pub struct DiscoveryCarousel {
    state: DiscoveryState,
    epoch: Instant,
    image_cache: Entity<DiscoveryImageCache>,
    thumb_tx: Sender<CarouselThumbJob>,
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
        thumb_tx: Sender<CarouselThumbJob>,
        thumb_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: DiscoveryState::default(),
            epoch: Instant::now(),
            image_cache: DiscoveryImageCache::new(cx),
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

    fn now(&self) -> f64 {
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

    fn send_thumb_requests(&mut self) {
        for (key, src) in self.state.take_thumb_requests() {
            let _ = self.thumb_tx.try_send(CarouselThumbJob {
                target: ThumbTarget::Carousel(key),
                source_path: src,
                cache_dir: self.thumb_dir.clone(),
            });
        }
    }

    /// Hands model events to the app after the current frame (never mid-draw).
    fn flush_events(&mut self, window: &Window, cx: &mut Context<Self>) {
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

    fn emit_now(&mut self, cx: &mut Context<Self>) {
        for ev in self.state.take_events() {
            cx.emit(ev);
        }
    }

    /// Requests the next vsync frame while something moves; otherwise sleeps
    /// until the model's next deadline.
    fn schedule(&mut self, t: f64, window: &Window, cx: &mut Context<Self>) {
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

    fn hit(&self, pos: Point<Pixels>) -> Option<u64> {
        let x = f32::from(pos.x - self.origin.x);
        let y = f32::from(pos.y - self.origin.y);
        self.rects
            .iter()
            .rev()
            .find(|r| r.contains(x, y))
            .map(|r| r.id)
    }

    /// The card and the row band under a window position.
    fn pointer_target(&self, pos: Point<Pixels>) -> (Option<u64>, Option<usize>) {
        let y = f32::from(pos.y - self.origin.y);
        let row = self.state.metrics.and_then(|m| m.row_at(y));
        (self.hit(pos), row)
    }

    fn prepaint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Hitbox {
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

    fn paint(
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
            for (r, img) in rects.iter().zip(frame_images.drain(..)) {
                self.paint_tile(r, img, m.card_w, dim, t, &base_font, &title_font, window, cx);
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

    fn register_listeners(&self, hitbox: Hitbox, window: &mut Window, cx: &mut Context<Self>) {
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

    fn ensure_text_entry(
        &mut self,
        r: &TileRect,
        base_w: f32,
        base_font: &Font,
        title_font: &Font,
        cx: &App,
    ) -> &mut TileText {
        let width = base_w - TEXT_PAD_X * 2.0;
        let needs_rebuild = self
            .texts
            .get(&r.id)
            .is_none_or(|t| t.width != width);
        if needs_rebuild {
            let cand = self.state.candidate(r.cand);
            let truncate = |text: &str, font: &Font, size: f32| -> SharedString {
                if text.is_empty() {
                    return SharedString::default();
                }
                let text = SharedString::from(text.to_string());
                let run = text_run(text.len(), font.clone(), gpui_kit::black());
                let mut wrapper = cx.text_system().line_wrapper(font.clone(), px(size));
                wrapper
                    .truncate_line(text, px(width), "…", &[run], TruncateFrom::End)
                    .0
            };
            let title = truncate(&cand.title, title_font, TITLE_SIZE);
            let author = truncate(&cand.author, base_font, AUTHOR_SIZE);
            self.texts.insert(
                r.id,
                TileText {
                    width,
                    title,
                    author,
                    title_line: None,
                    author_line: None,
                },
            );
        }
        self.texts.get_mut(&r.id).expect("inserted above")
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_tile(
        &mut self,
        r: &TileRect,
        image: Option<std::sync::Arc<RenderImage>>,
        base_w: f32,
        dim: f32,
        t: f64,
        base_font: &Font,
        title_font: &Font,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = palette();
        let f = r.focus;
        let s = r.select;
        let bounds = Bounds::new(
            point(self.origin.x + px(r.x), self.origin.y + px(r.y)),
            size(px(r.w), px(r.h)),
        );
        let inner = Bounds::new(
            bounds.origin + point(px(1.), px(1.)),
            size(bounds.size.width - px(2.), bounds.size.height - px(2.)),
        );
        let radius = px(CARD_RADIUS);
        let inner_radius = px(CARD_RADIUS - 1.0);

        // Lift: a crisp drop shadow plus a cool silver halo, both scaled by focus
        // and smoothly boosted on selection. Tighter blur radii keep shadow
        // fragment cost low on integrated/low-end GPUs.
        if f > 0.01 {
            let halo = 0.2 + 0.16 * s;
            window.paint_drop_shadows(
                bounds,
                Corners::all(radius),
                &[
                    BoxShadow {
                        color: hsla(0.0, 0.0, 0.0, 0.52 * f),
                        offset: point(px(0.), px(8. * f)),
                        blur_radius: px(18.),
                        spread_radius: px(0.),
                        inset: false,
                    },
                    BoxShadow {
                        color: hsla(215. / 360., 0.25, 0.92, halo * f),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(10.),
                        spread_radius: px(1. + s),
                        inset: false,
                    },
                ],
            );
        }

        window.paint_quad(fill(bounds, p.surface_raised).corner_radii(radius));

        // Artwork, fading in once its texture is ready.
        if let Some(image) = image {
            let _ = window.paint_image(inner, inner, Corners::all(inner_radius), image, 0, false);
            let alpha = DiscoveryState::image_alpha_at(r.image_ready_at, t);
            if alpha < 1.0 {
                window.paint_quad(
                    fill(inner, p.surface_raised.opacity(1.0 - alpha)).corner_radii(inner_radius),
                );
            }
        }

        // Bottom scrim so titles stay legible over busy artwork.
        let scrim_h = (r.h * 0.58).round();
        let scrim = Bounds::new(
            point(inner.origin.x, inner.bottom() - px(scrim_h)),
            size(inner.size.width, px(scrim_h)),
        );
        window.paint_quad(
            fill(
                scrim,
                linear_gradient(
                    180.,
                    linear_color_stop(hsla(0., 0., 0.03, 0.0), 0.0),
                    linear_color_stop(hsla(0., 0., 0.03, 0.9), 1.0),
                ),
            )
            .corner_radii(Corners {
                top_left: px(0.),
                top_right: px(0.),
                bottom_left: inner_radius,
                bottom_right: inner_radius,
            }),
        );

        // Title and author painted from cached ShapedLines so animation frames
        // avoid re-running HarfBuzz shaping on every card.
        let reveal = smoothstep(((f - 0.2) / 0.7).clamp(0.0, 1.0));
        let title_bucket = (f.clamp(0.0, 1.0) * 20.0).round() as u8;
        let author_bucket = (reveal.clamp(0.0, 1.0) * 20.0).round() as u8;
        let base_y = inner.bottom() - px(9.);
        let text_x = inner.origin.x + px(TEXT_PAD_X);
        let entry = self.ensure_text_entry(r, base_w, base_font, title_font, cx);

        if !entry.title.is_empty() {
            let title_y = base_y - px(16.) - px((14. * reveal).round());
            if entry
                .title_line
                .as_ref()
                .is_none_or(|(b, _)| *b != title_bucket)
            {
                let opacity = 0.86 + 0.14 * (f32::from(title_bucket) / 20.0);
                let run = text_run(entry.title.len(), title_font.clone(), p.text.opacity(opacity));
                let shaped = window.text_system().shape_line(
                    entry.title.clone(),
                    px(TITLE_SIZE),
                    &[run],
                    None,
                );
                entry.title_line = Some((title_bucket, shaped));
            }
            if let Some((_, line)) = &entry.title_line {
                let _ = line.paint(point(text_x, title_y), px(16.), TextAlign::Left, None, window, cx);
            }
        }
        if reveal > 0.01 && !entry.author.is_empty() {
            if entry
                .author_line
                .as_ref()
                .is_none_or(|(b, _)| *b != author_bucket)
            {
                let opacity = f32::from(author_bucket) / 20.0;
                let run = text_run(entry.author.len(), base_font.clone(), p.text_muted.opacity(opacity));
                let shaped = window.text_system().shape_line(
                    entry.author.clone(),
                    px(AUTHOR_SIZE),
                    &[run],
                    None,
                );
                entry.author_line = Some((author_bucket, shaped));
            }
            if let Some((_, line)) = &entry.author_line {
                let _ = line.paint(point(text_x, base_y - px(14.)), px(14.), TextAlign::Left, None, window, cx);
            }
        }

        // Specular sheen across the top edge.
        if f > 0.02 {
            let sheen = Bounds::new(
                point(inner.origin.x + px(14.), inner.origin.y),
                size(inner.size.width - px(28.), px(1.)),
            );
            window.paint_quad(fill(
                sheen,
                linear_gradient(
                    90.,
                    linear_color_stop(hsla(215. / 360., 0.2, 0.98, 0.04 * f), 0.0),
                    linear_color_stop(hsla(215. / 360., 0.2, 1.0, 0.42 * f), 1.0),
                ),
            ));
        }

        // Border, warming from the plain hairline to silver.
        let silver = mix(
            hsla(215. / 360., 0.16, 0.88, 0.8),
            hsla(215. / 360., 0.22, 0.96, 0.95),
            s,
        );
        window.paint_quad(quad(
            bounds,
            radius,
            transparent_black(),
            px(1.),
            mix(p.border, silver, f),
            BorderStyle::Solid,
        ));

        // Everything but the selected card darkens while one is selected.
        let dim_amount = dim * (1.0 - s);
        if dim_amount > 0.003 {
            window.paint_quad(
                fill(bounds, hsla(0., 0., 0.02, 0.52 * dim_amount)).corner_radii(radius),
            );
        }
    }

    /// Uploads textures of cards about to scroll in, a few per frame, so a
    /// card never enters blank or stalls a frame on a burst of uploads.
    fn warm_offscreen(&mut self, bounds: Bounds<Pixels>, t: f64, window: &mut Window, cx: &mut Context<Self>) {
        let mut warm = std::mem::take(&mut self.warm);
        self.state.offscreen_unwarmed(&mut warm);
        let pending: Vec<(u64, u64, std::sync::Arc<std::path::Path>)> = warm
            .iter()
            .filter_map(|&(id, cand_idx)| {
                let cand = self.state.candidate(cand_idx);
                cand.thumb.clone().map(|p| (id, cand.thumb_key, p))
            })
            .take(WARM_PER_FRAME * 4)
            .collect();
        self.warm = warm;
        if pending.is_empty() {
            return;
        }
        let offscreen = Bounds::new(bounds.origin, size(px(1.), px(1.)));
        let mut warmed = 0;
        let mut loaded_left = false;
        let mut ready_ids = Vec::new();
        self.image_cache.update(cx, |cache, cx| {
            for (id, key, path) in pending {
                if let Some(Ok(image)) = cache.load_path(key, &path, window, cx) {
                    if warmed >= WARM_PER_FRAME {
                        loaded_left = true;
                        break;
                    }
                    window.with_content_mask(
                        Some(ContentMask {
                            bounds: Bounds::new(bounds.origin, size(px(0.), px(0.))),
                        }),
                        |window| {
                            let _ = window.paint_image(
                                offscreen,
                                offscreen,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        },
                    );
                    ready_ids.push(id);
                    warmed += 1;
                }
            }
        });
        for id in ready_ids {
            // Already on the GPU: no fade-in once it glides into view.
            self.state.mark_image_ready(id, t - IMAGE_FADE_S);
        }
        if loaded_left {
            window.request_animation_frame();
        }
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

impl ProgressionApp {
    /// The "Everything is up to date" message shown above the carousel.
    /// Single-line "No delta" strip used by the minimal (`None`) empty view.
    pub(crate) fn render_empty_delta_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let active_count = self.snapshot.active.len();
        let summary = format!("{active_count} active mods match the Progression pack");

        h_flex()
            .h(px(44.))
            .flex_none()
            .px_4()
            .items_center()
            .justify_between()
            .gap_3()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(metal(icon::DELTA, px(14.)).opacity(0.9))
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child("No delta"),
                    )
                    .child(div().flex_none().text_sm().text_color(p.text_subtle).child("·"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(summary),
                    ),
            )
            .child(self.render_undo_redo(cx))
    }

    /// Minimal empty state (the `None` empty-delta view, or no mods to show).
    pub(crate) fn render_empty_delta_none(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_empty_delta_bar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_8()
                    .child(metal(icon::DELTA, px(34.)).opacity(0.65))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("Everything is up to date"),
                    ),
            )
    }

    /// The carousel view, which also draws the message above its cards.
    pub(crate) fn render_discovery_carousel(&self) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette().canvas)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.discovery.clone()),
            )
    }

    // ─── Discovery lifecycle hooks ───

    pub(crate) fn sync_discovery_pool(&mut self, cx: &mut Context<Self>) {
        let fingerprint = fingerprint_active(&self.snapshot.active);
        let active_count = self.snapshot.active.len();
        let candidates = build_candidates(
            &self.snapshot.active,
            &self.local_index,
            &self.dirs.thumbnails_dir,
        );
        let has_pool = !candidates.is_empty();
        let rebuilt = self
            .discovery
            .update(cx, |carousel, cx| carousel.set_pool(fingerprint, candidates, active_count, cx));
        if rebuilt {
            self.discovery_has_pool = has_pool;
            self.discovery_focus_key = None;
        }
    }

    pub(crate) fn is_discovery_active(&self) -> bool {
        self.is_confirmed_empty_delta()
            && self.config.empty_delta_view == crate::config::EmptyDeltaView::Discovery
            && self.discovery_has_pool
    }

    pub(crate) fn on_discovery_event(&mut self, ev: &DiscoveryEvent, cx: &mut Context<Self>) {
        match ev {
            DiscoveryEvent::Preview(key) => {
                self.discovery_focus_key = Some(key.clone());
                if self.is_discovery_active() {
                    self.show_discovery_preview(key);
                    cx.notify();
                }
            }
        }
    }

    /// Shows the carousel's focused mod when it becomes visible again.
    pub(crate) fn resume_discovery(&mut self, cx: &mut Context<Self>) {
        if !self.is_discovery_active() {
            return;
        }
        if let Some(key) = self.discovery_focus_key.clone() {
            self.show_discovery_preview(&key);
        }
        self.discovery.update(cx, |carousel, cx| carousel.on_shown(cx));
    }

    pub(crate) fn show_discovery_preview(&mut self, preview_key: &str) {
        if self
            .main_preview
            .shown
            .as_ref()
            .is_some_and(|p| p.key == preview_key)
        {
            return;
        }
        if let Some(preview) = self.find_preview(preview_key) {
            self.request_lazy_metadata(&preview);
            self.main_preview.clear_nav();
            self.main_preview.pinned = None;
            self.main_preview.set_shown(Some(preview));
        }
    }
}
