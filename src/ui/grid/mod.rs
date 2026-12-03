//! The column grid shared by the three tabs and the Entire List popup.

mod drag;
mod header_row;
mod row;
mod toolbar;

pub use drag::DraggedRows;

use crate::ui::app::{Modal, ProgressionApp};
use crate::ui::widgets::labeled_button;
use crate::ui::state::{Column, GridKind};
use crate::ui::theme::{flat, icon, metal, palette};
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
    pub(crate) fn render_grid_panel(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_grid_toolbar(kind, cx))
            .child(self.render_grid(kind, cx))
    }

    /// Column header plus rows (or the loading or empty state).
    pub(crate) fn render_grid(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let loading = self.mods_config.is_none();
        let count = self.grids.get(kind).order.len();
        let body = if loading && !self.is_refreshing && self.refresh_error.is_some() {
            self.render_grid_error(cx).into_any_element()
        } else if loading {
            self.render_grid_skeleton().into_any_element()
        } else if count == 0 {
            self.render_grid_empty(kind).into_any_element()
        } else {
            let scroll = self.scrolls.get(kind).clone();
            div()
                .relative()
                .flex_1()
                .min_h_0()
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
    }

    fn render_grid_empty(&self, kind: GridKind) -> impl IntoElement {
        let p = palette();
        let (glyph, title, hint): (&str, &str, String) = match kind {
            GridKind::Delta => (
                icon::DONE,
                "Up to date",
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
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_8()
            .child(
                metal(glyph, px(34.)).with_animation(
                    ElementId::Name(format!("empty-{}", kind.slug()).into()),
                    Animation::new(Duration::from_millis(420)).with_easing(ease_out_quint()),
                    |el, t| el.opacity(t).mt(px(8. * (1. - t))),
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
    fn render_grid_error(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    /// Placeholder rows that breathe while the first scan runs.
    fn render_grid_skeleton(&self) -> impl IntoElement {
        let p = palette();
        v_flex().flex_1().children((0..12).map(move |i| {
            let width = [0.62, 0.48, 0.71, 0.55, 0.4, 0.66][i % 6];
            h_flex()
                .h(px(ROW_HEIGHT))
                .px_3()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(p.border_subtle)
                .child(div().size(px(16.)).rounded_full().bg(p.surface_hover))
                .child(
                    div()
                        .h(px(10.))
                        .w(relative(width))
                        .rounded_full()
                        .bg(p.surface_hover),
                )
                .with_animation(
                    ("skeleton-row", i),
                    Animation::new(Duration::from_millis(1400))
                        .repeat()
                        .with_easing(pulsating_between(0.35, 0.9)),
                    |el, t| el.opacity(t),
                )
        }))
    }
}
