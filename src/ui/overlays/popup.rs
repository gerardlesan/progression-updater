//! Shared modal popup window shell, standardized footer/buttons, and smooth
//! vertical scroll viewport with an auto-hiding themed scrollbar.

use crate::ui::app::ProgressionApp;
use crate::ui::theme::{Round, Shape, Sides, flat, icon, metal, metal_fill, metal_fill_hover, palette};
use crate::ui::widgets::icon_button;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Exponential approach rate (1/s) for mouse-wheel smooth scrolling.
/// 52/s settles a wheel notch in ~3–4 frames (~55–65 ms): just enough motion
/// to show scroll direction without dragging or blurring on slower panels.
const SMOOTH_SCROLL_RATE: f32 = 52.0;
/// Pixels scrolled per mouse-wheel line (3-line notch ≈ 84 px).
const WHEEL_LINE_PX: f32 = 28.0;
/// Threshold below which a smooth scroll snaps cleanly to its target and stops.
const SETTLE_EPSILON_PX: f32 = 2.0;
/// Delta above which an external offset change (e.g. scrollbar thumb drag) cancels gliding.
const EXTERNAL_CHANGE_EPSILON_PX: f32 = 2.0;

/// Pure frame step for exponential smooth scrolling.
/// Returns `(next_y, still_animating)`.
fn step_smooth_scroll(current: f32, target: f32, dt_secs: f32) -> (f32, bool) {
    let diff = target - current;
    if diff.abs() <= SETTLE_EPSILON_PX {
        return (target, false);
    }
    let dt = dt_secs.clamp(0.001, 0.05);
    let alpha = 1.0 - (-dt * SMOOTH_SCROLL_RATE).exp();
    let next = current + diff * alpha;
    if (target - next).abs() <= SETTLE_EPSILON_PX {
        (target, false)
    } else {
        (next, true)
    }
}

#[derive(Default)]
struct SmoothScrollInner {
    current_y: f32,
    target_y: f32,
    last_applied_y: f32,
    last_frame: Option<Instant>,
    animating: bool,
}

/// Vertical scroll handle with exponential mouse-wheel smoothing and a sleek
/// themed scrollbar that stays visible only while content overflows.
#[derive(Clone, Default)]
pub(crate) struct SmoothScroll {
    handle: ScrollHandle,
    inner: Rc<RefCell<SmoothScrollInner>>,
}

impl SmoothScroll {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Cancels any active glide and jumps back to the top (called when opening
    /// or closing a popup so each popup starts freshly at offset 0).
    pub(crate) fn reset(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.animating = false;
        inner.current_y = 0.0;
        inner.target_y = 0.0;
        inner.last_applied_y = 0.0;
        inner.last_frame = None;
        self.handle.set_offset(point(px(0.), px(0.)));
    }

    /// Builds the themed vertical scrollbar. `ScrollbarMode::Always` keeps the
    /// thumb visible whenever scrolling is needed, while `Scrollbar`'s own
    /// overflow check (`scroll_area_size <= scroll_viewport_size`) omits it
    /// completely whenever all content fits.
    pub(crate) fn vertical_scrollbar(&self) -> Scrollbar {
        Scrollbar::vertical(&self.handle)
            .mode(ScrollbarMode::Always)
            .styles(|s| {
                s.track(|t| t.width(px(12.)).bg(transparent_black()))
                    .track_hover(|t| t.width(px(12.)).bg(transparent_black()))
                    .track_active(|t| t.width(px(12.)).bg(transparent_black()))
                    .thumb(|t| {
                        t.width(px(5.))
                            .inset(px(3.))
                            .radius(px(4.))
                            .min_length(px(36.))
                    })
                    .thumb_hover(|t| {
                        t.width(px(7.))
                            .inset(px(2.))
                            .radius(px(4.))
                            .min_length(px(36.))
                    })
                    .thumb_active(|t| {
                        t.width(px(7.))
                            .inset(px(2.))
                            .radius(px(4.))
                            .min_length(px(36.))
                    })
            })
    }

    /// Wraps `content` in a non-shrinking vertical scroll viewport paired with
    /// smooth wheel scrolling and an auto-hiding scrollbar.
    pub(crate) fn viewport(
        &self,
        id: impl Into<ElementId>,
        content: AnyElement,
        floating_overlay: Option<AnyElement>,
    ) -> AnyElement {
        let scroll = self.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id(id)
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.handle)
                    .child(
                        v_flex()
                            .w_full()
                            .min_h_full()
                            .flex_none()
                            .on_scroll(move |ev, window, cx| {
                                scroll.handle_scroll_event(ev, window, cx);
                            })
                            .child(content),
                    ),
            )
            .child(self.vertical_scrollbar())
            .children(floating_overlay)
            .into_any_element()
    }

    fn handle_scroll_event(&self, event: &ScrollEvent, window: &mut Window, cx: &mut App) {
        let max_y = f32::from(self.handle.max_offset().y).max(0.0);
        if max_y <= 0.5 {
            return;
        }

        // High-precision trackpad gestures (or reduced motion) apply directly so
        // OS momentum feels 1:1 without double-smoothing.
        if matches!(event.delta, ScrollDelta::Pixels(_)) || cx.reduce_motion() {
            let delta_y = f32::from(event.delta.pixel_delta(px(WHEEL_LINE_PX)).y);
            if delta_y.abs() < 0.01 {
                return;
            }
            let cur = self.handle.offset();
            let next_y = (f32::from(cur.y) + delta_y).clamp(-max_y, 0.0);
            {
                let mut inner = self.inner.borrow_mut();
                inner.animating = false;
                inner.current_y = next_y;
                inner.target_y = next_y;
                inner.last_applied_y = next_y;
                inner.last_frame = None;
            }
            self.handle.set_offset(point(cur.x, px(next_y.round())));
            cx.stop_propagation();
            window.refresh();
            return;
        }

        let delta_y = f32::from(event.delta.pixel_delta(px(WHEEL_LINE_PX)).y);
        if delta_y.abs() < 0.01 {
            return;
        }

        let actual_y = f32::from(self.handle.offset().y);
        let should_start = {
            let mut inner = self.inner.borrow_mut();
            let externally_moved =
                !inner.animating || (actual_y - inner.last_applied_y).abs() > EXTERNAL_CHANGE_EPSILON_PX;
            if externally_moved {
                inner.current_y = actual_y;
                inner.target_y = actual_y;
                inner.last_applied_y = actual_y;
            }
            inner.target_y = (inner.target_y + delta_y).clamp(-max_y, 0.0);
            if (inner.target_y - inner.current_y).abs() <= SETTLE_EPSILON_PX {
                false
            } else if !inner.animating {
                inner.animating = true;
                inner.last_frame = Some(Instant::now());
                true
            } else {
                false
            }
        };

        cx.stop_propagation();
        if should_start {
            self.schedule_frame(window);
        }
    }

    fn schedule_frame(&self, window: &mut Window) {
        let this = self.clone();
        window.on_next_frame(move |window, _cx| {
            this.tick_frame(window);
        });
    }

    fn tick_frame(&self, window: &mut Window) {
        let now = Instant::now();
        let cur_offset = self.handle.offset();
        let actual_y = f32::from(cur_offset.y);
        let max_y = f32::from(self.handle.max_offset().y).max(0.0);

        let step = {
            let mut inner = self.inner.borrow_mut();
            if !inner.animating {
                return;
            }
            // Yield immediately if the user dragged the scrollbar thumb mid-glide.
            if (actual_y - inner.last_applied_y).abs() > EXTERNAL_CHANGE_EPSILON_PX {
                inner.animating = false;
                inner.current_y = actual_y;
                inner.target_y = actual_y;
                inner.last_applied_y = actual_y;
                inner.last_frame = None;
                return;
            }
            inner.target_y = inner.target_y.clamp(-max_y, 0.0);
            let dt = inner
                .last_frame
                .replace(now)
                .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32());
            let (next_y, keep_going) = step_smooth_scroll(inner.current_y, inner.target_y, dt);
            inner.current_y = next_y;
            let snapped = next_y.round().clamp(-max_y, 0.0);
            inner.last_applied_y = snapped;
            inner.animating = keep_going;
            if !keep_going {
                inner.last_frame = None;
            }
            (snapped, keep_going)
        };

        self.handle.set_offset(point(cur_offset.x, px(step.0)));
        window.refresh();
        if step.1 {
            self.schedule_frame(window);
        }
    }
}

/// Content area of a [`PopupWindow`].
pub(crate) enum PopupBody {
    /// Non-shrinking scrollable body with smooth wheel scrolling and an
    /// auto-hiding vertical scrollbar.
    Scrollable {
        scroll: SmoothScroll,
        content: AnyElement,
        /// Optional floating element rendered above the scroll viewport (e.g. a dropdown).
        overlay: Option<AnyElement>,
    },
    /// Custom layout (e.g. Entire List's split grid/preview or an empty state).
    Custom(AnyElement),
}

/// Standardized popup footer: optional muted helper note on the left, action
/// buttons aligned on the right.
pub(crate) struct PopupFooter {
    pub note: Option<String>,
    pub actions: Vec<AnyElement>,
}

/// Official modal popup specification rendered by [`ProgressionApp::render_popup`].
pub(crate) struct PopupWindow {
    pub id: &'static str,
    pub width: Length,
    pub height: Length,
    pub glyph: &'static str,
    pub title: &'static str,
    pub subtitle: String,
    pub body: PopupBody,
    pub footer: Option<PopupFooter>,
}

/// Secondary ghost button for popup footers (e.g. "Cancel", "Reset to defaults").
pub(crate) fn popup_ghost_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let p = palette();
    div()
        .id(id)
        .h(px(34.))
        .px_3p5()
        .flex()
        .items_center()
        .round(Round::BUTTON)
        .text_sm()
        .text_color(p.text_muted)
        .cursor_pointer()
        .hover(move |s| s.bg(p.wash_selected).text_color(p.text))
        .child(label.into())
}

/// Primary metallic action button for popup footers (e.g. "Save", "Roll back").
pub(crate) fn popup_primary_button(
    id: impl Into<ElementId>,
    glyph: Option<&'static str>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    let p = palette();
    h_flex()
        .id(id)
        .h(px(34.))
        .px_4()
        .gap_2()
        .items_center()
        .round(Round::BUTTON)
        .border_1()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .map(|el| {
            if enabled {
                el.bg(metal_fill())
                    .border_color(p.silver)
                    .text_color(p.on_silver)
                    .cursor_pointer()
                    .hover(|s| s.bg(metal_fill_hover()))
                    .when_some(glyph, |el, g| el.child(flat(g, px(15.), p.on_silver)))
            } else {
                el.bg(p.surface_raised)
                    .border_color(p.border)
                    .text_color(p.text_subtle)
                    .when_some(glyph, |el, g| el.child(metal(g, px(15.)).opacity(0.3)))
            }
        })
        .child(label.into())
}

/// Destructive red button for popup footers (e.g. "Delete permanently").
pub(crate) fn popup_danger_button(
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let p = palette();
    h_flex()
        .id(id)
        .h(px(34.))
        .px_3p5()
        .gap_1p5()
        .items_center()
        .round(Round::BUTTON)
        .border_1()
        .border_color(p.danger.opacity(0.6))
        .bg(p.danger.opacity(0.18))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.danger)
        .cursor_pointer()
        .hover(move |s| s.bg(p.danger.opacity(0.28)))
        .child(flat(glyph, px(14.), p.danger))
        .child(label.into())
}

impl ProgressionApp {
    /// Renders an official modal popup with an occluding backdrop, standardized
    /// header, smooth-scrollable or custom body, and standardized footer.
    pub(crate) fn render_popup(&self, popup: PopupWindow, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let generation = self.modal_generation as usize;
        let id = popup.id;

        let header = h_flex()
            .flex_none()
            .flush(Round::PANEL, Sides::TOP)
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(metal(popup.glyph, px(18.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(popup.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .truncate()
                            .child(popup.subtitle),
                    ),
            )
            .child(
                icon_button((id, 2usize), icon::CLOSE, "Close (Esc)", None, true)
                    .on_click(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
            );

        let body = match popup.body {
            PopupBody::Scrollable {
                scroll,
                content,
                overlay,
            } => scroll.viewport((id, 3usize), content, overlay),
            PopupBody::Custom(el) => el,
        };
        // Without a footer the body meets the panel's bottom corners. Its
        // content is arbitrary (and may scroll), so it cannot be shaped:
        // keep it one inner radius above that edge instead.
        let body = if popup.footer.is_none() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .pb(Round::PANEL.inner())
                .child(body)
                .into_any_element()
        } else {
            body
        };

        let footer = popup.footer.map(|f| {
            let has_note = f.note.is_some();
            h_flex()
                .flex_none()
                .flush(Round::PANEL, Sides::BOTTOM)
                .px_4()
                .py(px(12.))
                .gap_3()
                .items_center()
                .map(|el| if has_note { el.justify_between() } else { el.justify_end() })
                .border_t_1()
                .border_color(p.border_subtle)
                .bg(p.surface)
                .when_some(f.note, |el, note| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(note),
                    )
                })
                .child(h_flex().flex_none().gap_2().items_center().children(f.actions))
        });

        let panel = v_flex()
            .id((id, 1usize))
            .relative()
            .w(popup.width)
            .h(popup.height)
            .max_w(relative(0.94))
            .max_h(relative(0.9))
            .round(Round::PANEL)
            .bg(p.canvas)
            .border_1()
            .border_color(p.border)
            .shadow_2xl()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .children(footer)
            .with_animation(
                (id, generation),
                Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                |el, t| el.opacity(t).top(px(10. * (1. - t))),
            );

        div()
            .id((id, 0usize))
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(p.overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
            )
            .child(panel)
            .with_animation(
                ("modal-backdrop", generation),
                Animation::new(Duration::from_millis(160)),
                |el, t| el.opacity(t),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn smooth_scroll_approaches_target_monotonically_and_settles() {
        let mut y = 0.0f32;
        let target = -168.0f32;
        let mut frames = 0;
        loop {
            let (next, running) = step_smooth_scroll(y, target, 1.0 / 60.0);
            assert!(
                next <= y && next >= target,
                "step must move monotonically toward target: prev={y} next={next} target={target}"
            );
            y = next;
            frames += 1;
            if !running {
                break;
            }
            assert!(frames < 120, "smooth scroll should settle within 2 seconds");
        }
        assert_eq!(y, target);
        assert!(
            (2..=8).contains(&frames),
            "should glide briefly over a few frames (not teleport or drag), got {frames}"
        );
    }

    #[::core::prelude::v1::test]
    fn smooth_scroll_snaps_immediately_within_epsilon() {
        let (next, running) = step_smooth_scroll(-98.5, -100.0, 1.0 / 60.0);
        assert_eq!(next, -100.0);
        assert!(!running);
    }
}
