//! The column grid shared by the three tabs and the Entire List popup.

mod drag;
mod header_row;
mod row;
mod toolbar;

pub use drag::DraggedRows;
pub(crate) use row::render_safety_indicator;

use crate::ui::app::{Modal, ProgressionApp};
use crate::ui::state::{Column, GridKind};
use crate::ui::theme::{flat, icon, metal, palette, progress_fill};
use crate::ui::widgets::labeled_button;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use std::ops::Range;
use std::time::Duration;

pub(crate) const ROW_HEIGHT: f32 = 38.;
pub(crate) const CHECK_COLUMN_WIDTH: f32 = 44.;

/// A cell sized and aligned for its column, shared by headers and rows.
pub(crate) fn cell(column: Column) -> Div {
    let el = match column.width() {
        Some(w) => div().w(px(w)).flex_none(),
        None => div().flex_1().min_w_0(),
    };
    let el = el.flex().items_center().pr_3();
    if column.centered() {
        el.justify_center().pr_0()
    } else if column.align_end() {
        el.justify_end()
    } else {
        el
    }
}

impl ProgressionApp {
    /// A tab's grid with its toolbar.
    pub(crate) fn render_grid_panel(
        &self,
        kind: GridKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_grid_toolbar(kind, cx))
            .child(self.render_grid(kind, cx))
    }

    /// Column header plus rows (or the real loading bar or confirmed empty state).
    pub(crate) fn render_grid(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let loading_initial = self.mods_config.is_none();
        let count = self.grids.get(kind).order.len();
        let waiting_for_delta_confirm =
            kind == GridKind::Delta && count == 0 && (!self.has_confirmed_delta || self.is_refreshing);

        if loading_initial && !self.is_refreshing && self.refresh_error.is_some() {
            return self.render_grid_error(cx).into_any_element();
        }
        if loading_initial || waiting_for_delta_confirm {
            return self.render_loading_bar(cx).into_any_element();
        }

        let slot = Self::slot_for(kind);
        let body = if count == 0 {
            self.render_grid_empty(kind, cx).into_any_element()
        } else {
            let scroll = self.scrolls.get(kind).clone();
            div()
                .id(ElementId::Name(format!("grid-body-{}", kind.slug()).into()))
                .relative()
                .flex_1()
                .min_h_0()
                // Clicking empty space below the rows in the grid column clears the implicit pin.
                .on_click(cx.listener(move |this, _, _, cx| this.unpin_preview(slot, cx)))
                .child(
                    uniform_list(
                        ElementId::Name(format!("grid-{}", kind.slug()).into()),
                        count,
                        cx.processor(move |this, range: Range<usize>, _window, cx| {
                            range
                                .map(|pos| this.render_grid_row(kind, pos, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .size_full()
                    .track_scroll(&scroll),
                )
                .child(Scrollbar::vertical(&scroll))
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .child(self.render_grid_header(kind, cx))
            .child(body)
            .into_any_element()
    }

    /// Real progress loading bar shown while mods and Steam Workshop metadata load,
    /// with no placeholder skeleton rows or empty templates.
    pub(crate) fn render_loading_bar(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let frac = self.refresh_progress.fraction.clamp(0.03, 1.0);
        let percent = (frac * 100.0).round() as u32;
        let label = self.refresh_progress.label.clone();

        v_flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_8()
            .child(
                v_flex()
                    .w(px(360.))
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(p.text_muted)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(format!("{percent}%")),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(10.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(p.surface_raised)
                            .border_1()
                            .border_color(p.border_strong)
                            .child(
                                div()
                                    .absolute()
                                    .inset(px(1.))
                                    .rounded_full()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .bg(progress_fill())
                                            .with_spring(
                                                "initial-load-fill",
                                                SpringAnimation::new(SpringConfig::new(
                                                    260., 28., 1.,
                                                ))
                                                .to(frac)
                                                .from(0.0),
                                                |el, f| el.w(relative(f.clamp(0.0, 1.0))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .w(px(72.))
                                            .bg(linear_gradient(
                                                90.,
                                                linear_color_stop(hsla(0.0, 0.0, 1.0, 0.0), 0.0),
                                                linear_color_stop(hsla(0.0, 0.0, 1.0, 0.14), 1.0),
                                            ))
                                            .with_animation(
                                                "initial-load-sheen",
                                                Animation::new(Duration::from_millis(1400))
                                                    .repeat(),
                                                |el, t| el.left(px(-72. + 432. * t)),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    fn render_grid_empty(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let slot = Self::slot_for(kind);
        let (glyph, title, hint): (&str, &str, String) = match kind {
            GridKind::Delta => (
                icon::DELTA,
                "No delta",
                format!(
                    "{} active mods match the Progression pack ({} upstream, {} dead entries skipped)",
                    self.snapshot.active.len(),
                    self.snapshot.upstream_live_ids.len(),
                    self.snapshot.dead_upstream_count
                ),
            ),
            GridKind::Hidden => (
                icon::HIDE,
                "Nothing hidden",
                "Select changes in Delta and hide them, or drag them onto the Hidden tab".into(),
            ),
            GridKind::Disabled => (
                icon::DISABLED,
                "No disabled mods",
                "Mods you disable from the Entire List show up here".into(),
            ),
            GridKind::Entire => (icon::SEARCH, "No matches", "Try fewer letters".into()),
        };
        v_flex()
            .id(ElementId::Name(format!("empty-area-{}", kind.slug()).into()))
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_8()
            .on_click(cx.listener(move |this, _, _, cx| this.unpin_preview(slot, cx)))
            .child(
                div()
                    .relative()
                    .child(metal(glyph, px(34.)))
                    .with_animation(
                        ElementId::Name(format!("empty-{}", kind.slug()).into()),
                        Animation::new(Duration::from_millis(420)).with_easing(ease_out_quint()),
                        |el, t| el.opacity(t).top(px(8. * (1. - t))),
                    ),
            )
            .child(
                div()
                    .mt_1()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_center()
                    .text_color(p.text_muted)
                    .child(hint),
            )
    }

    /// The first scan failed (usually RimWorld's files were not found).
    pub(crate) fn render_grid_error(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let err = self.refresh_error.clone().unwrap_or_default();
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_8()
            .child(flat(icon::WARNING, px(30.), p.warning))
            .child(
                div()
                    .mt_1()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child("Could not read your mods"),
            )
            .child(
                div()
                    .max_w(px(520.))
                    .text_sm()
                    .text_center()
                    .text_color(p.text_muted)
                    .child(err),
            )
            .child(
                h_flex()
                    .mt_2()
                    .gap_2()
                    .child(
                        labeled_button("error-settings", icon::SETTINGS, "Open Settings", true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_modal(Modal::Settings, window, cx)
                            })),
                    )
                    .child(
                        labeled_button("error-retry", icon::REFRESH, "Try again", true)
                            .on_click(cx.listener(|this, _, _, cx| this.trigger_refresh(cx))),
                    ),
            )
    }
}
