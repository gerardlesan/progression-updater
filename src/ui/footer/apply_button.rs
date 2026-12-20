//! Apply: idle → live progress bar → "Done!" with sparks → idle. The button
//! changes width on a spring; the fill is the app's `apply_meter` (moving every
//! frame, see `state::Meter`) inside the border, shaped concentric with it (see
//! `theme::Round`), and runs to 100% before sparks radiate outside the button
//! frame on completion.

use super::sparks::render_sparks;
use crate::ui::app::{ApplyState, ProgressionApp};
use crate::ui::state::GridKind;
use crate::ui::theme::{
    Round, Shape, Sides, flat, icon, metal_fill, metal_fill_hover, palette, progress_fill, sweep_band,
    sweep_to,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const IDLE_EMPTY_WIDTH: f32 = 86.;
const IDLE_SELECTED_WIDTH: f32 = 104.;
const DONE_WIDTH: f32 = 104.;
const RUNNING_WIDTH: f32 = 320.;
const HEIGHT: f32 = 36.;
/// The running sheen's share of the track (~70 px of 318).
const SHEEN_WIDTH: f32 = 0.22;
/// The done gleam's share of the track (~52 px of 102).
const GLEAM_WIDTH: f32 = 0.5;

fn spring() -> SpringAnimation {
    SpringAnimation::new(SpringConfig::new(360., 36., 1.))
}

impl ProgressionApp {
    pub(super) fn render_apply_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selections.get(GridKind::Delta).len();
        let finishing = self.apply_finishing();
        let width = match self.apply_state {
            ApplyState::Running => RUNNING_WIDTH,
            ApplyState::Done { .. } if finishing => RUNNING_WIDTH,
            ApplyState::Done { .. } => DONE_WIDTH,
            ApplyState::Idle if selected >= 100 => IDLE_SELECTED_WIDTH + 12.,
            ApplyState::Idle if selected >= 10 => IDLE_SELECTED_WIDTH + 6.,
            ApplyState::Idle if selected > 0 => IDLE_SELECTED_WIDTH,
            ApplyState::Idle => IDLE_EMPTY_WIDTH,
        };
        let done_sparks = match self.apply_state {
            ApplyState::Done { generation, .. } if !finishing => Some(
                div()
                    .absolute()
                    .inset_0()
                    .with_animation(
                        ("apply-sparks", generation as usize),
                        Animation::new(Duration::from_millis(1700)),
                        |el, t| el.child(render_sparks(t)),
                    ),
            ),
            _ => None,
        };
        let body = match &self.apply_state {
            ApplyState::Idle => self.render_apply_idle(cx),
            ApplyState::Running => self.render_apply_meter(),
            ApplyState::Done { .. } if finishing => self.render_apply_meter(),
            ApplyState::Done { generation, .. } => render_apply_done(*generation),
        };
        div()
            .relative()
            .h(px(HEIGHT))
            .flex_none()
            .children(done_sparks)
            .child(body)
            .with_spring("apply-width", spring().to(px(width)), |el, w| el.w(w))
    }

    fn render_apply_idle(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let selected = self.selections.get(GridKind::Delta).len();
        let blocker = if selected == 0 {
            Some("Select changes in Delta first")
        } else if !self.guard_status.can_sync_steam() {
            Some("Start Steam and close RimWorld first")
        } else {
            None
        };
        let enabled = blocker.is_none();
        div()
            .id("apply")
            .size_full()
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .gap_1p5()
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
                        .active(|s| s.opacity(0.85))
                        .on_click(cx.listener(|this, _, _, cx| this.apply_selected(cx)))
                } else {
                    el.bg(p.surface_raised)
                        .border_color(p.border)
                        .text_color(p.text_subtle)
                }
            })
            .child("Apply")
            .when(selected > 0, |el| {
                el.child(
                    div()
                        .min_w(px(18.))
                        .h(px(18.))
                        .px_1p5()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .text_xs()
                        .bg(if enabled {
                            p.on_silver.opacity(0.14)
                        } else {
                            p.wash_pinned
                        })
                        .child(selected.to_string()),
                )
            })
            .when_some(blocker, |el, why| {
                el.tooltip(move |window, cx| Tooltip::new(why).build(window, cx))
            })
            .into_any_element()
    }

    fn render_apply_meter(&self) -> AnyElement {
        render_apply_running(self.apply_meter.shown(), self.apply_meter.label().to_string())
    }
}

fn render_apply_running(shown: f32, label: String) -> AnyElement {
    let p = palette();
    // Floor, so 100% only shows once the job really finished.
    let percent = (shown.clamp(0.0, 1.0) * 100.0).floor() as u32;
    // A sliver stays visible at the very start.
    let fraction = shown.clamp(0.03, 1.0);
    let show_leading_edge = fraction < 0.985;

    div()
        .id("apply-running")
        .relative()
        .size_full()
        .round(Round::BUTTON)
        .bg(p.surface_raised)
        .border_1()
        .border_color(p.border_strong)
        // The track is the inside of the border (absolute insets start there).
        .child(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .h_full()
                        // Rounded at both ends: a square leading edge would
                        // poke out of the track's right end near 100%.
                        .flush(Round::BUTTON, Sides::ALL)
                        .bg(progress_fill())
                        .when(show_leading_edge, |el| {
                            el.border_r_1().border_color(p.silver.opacity(0.65))
                        })
                        .w(relative(fraction)),
                )
                // Sheen sweeping inside the track.
                .child(
                    sweep_band(Round::BUTTON, SHEEN_WIDTH)
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(hsla(0.0, 0.0, 1.0, 0.0), 0.0),
                            linear_color_stop(hsla(0.0, 0.0, 1.0, 0.10), 1.0),
                        ))
                        .with_animation(
                            "apply-sheen",
                            Animation::new(Duration::from_millis(1600)).repeat(),
                            |el, t| sweep_to(el, SHEEN_WIDTH, t, 1.0),
                        ),
                ),
        )
        .child(
            div()
                .relative()
                .size_full()
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .text_color(p.text)
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{percent}%")),
                ),
        )
        .into_any_element()
}

/// Smooth pop-in scale that overshoots gently (~1.12x) and settles at exactly 1.0,
/// unlike `bounce(...)` which returns back to 0.0 and hides the icon.
fn pop_settle_scale(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    // Cubic ease-out-back from 0.55 -> 1.0
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    let u = t - 1.0;
    let eased = 1.0 + C3 * u * u * u + C1 * u * u;
    0.55 + 0.45 * eased
}

fn render_apply_done(generation: u64) -> AnyElement {
    let p = palette();
    let anim_gen = generation as usize;
    div()
        .id("apply-done")
        .relative()
        .size_full()
        .round(Round::BUTTON)
        .bg(metal_fill())
        .border_1()
        .border_color(p.silver)
        // One-shot metallic gleam sweeping inside the border.
        .child(
            div()
                .absolute()
                .inset_0()
                .child(
                    sweep_band(Round::BUTTON, GLEAM_WIDTH)
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(hsla(0.0, 0.0, 1.0, 0.0), 0.0),
                            linear_color_stop(hsla(0.0, 0.0, 1.0, 0.35), 1.0),
                        ))
                        .with_animation(
                            ("apply-done-gleam", anim_gen),
                            Animation::new(Duration::from_millis(620)).with_easing(ease_out_quint()),
                            |el, t| sweep_to(el, GLEAM_WIDTH, t, 1.0 - t * 0.85),
                        ),
                ),
        )
        // Centered icon + label row that stays mathematically aligned at every frame.
        .child(
            div()
                .relative()
                .size_full()
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.on_silver)
                .child(
                    flat(icon::CHECK, px(15.), p.on_silver).with_animation(
                        ("apply-check", anim_gen),
                        Animation::new(Duration::from_millis(340)),
                        |svg, t| {
                            let s = pop_settle_scale(t);
                            svg.with_transformation(Transformation::scale(size(s, s)))
                        },
                    ),
                )
                .child(div().whitespace_nowrap().child("Done!"))
                .with_animation(
                    ("apply-done-content", anim_gen),
                    Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                    |el, t| el.opacity(0.25 + 0.75 * t),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::pop_settle_scale;

    #[::core::prelude::v1::test]
    fn done_check_scale_overshoots_and_settles_at_one() {
        assert!((pop_settle_scale(0.0) - 0.55).abs() < 1e-4);
        assert!(pop_settle_scale(0.55) > 1.0);
        assert!((pop_settle_scale(1.0) - 1.0).abs() < 1e-4);
    }
}
