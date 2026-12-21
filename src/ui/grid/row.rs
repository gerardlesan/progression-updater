//! One grid row: cells, hover-to-preview, click-to-pin, checkbox with
//! Shift ranges and drag painting, drag and drop onto tabs, and a flash when
//! the row has just arrived.

use super::{CHECK_COLUMN_WIDTH, DraggedRows, ROW_HEIGHT, cell};
use crate::rimworld::local_mods::ModSource;
use crate::safety::{EvidenceTone, SafetyReport, SafetyTier};
use crate::ui::app::ProgressionApp;
use crate::ui::preview::{format_bytes, format_date};
use crate::ui::state::{Column, GridKind, GridRow};
use crate::ui::theme::{change_glow, change_icon, flat, icon, metal, metallic_red_fill, palette};
use crate::ui::widgets::{CheckState, check_box};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

impl ProgressionApp {
    pub(super) fn render_grid_row(&self, kind: GridKind, pos: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let Some(row) = self.grids.get(kind).visible_row(pos) else {
            return div().into_any_element();
        };
        let key = row.key.clone();
        let locked = row.locked;
        let src_idx = row.src_idx;
        let selection = self.selections.get(kind);
        let selected = selection.contains(row.key.as_ref());
        let preview_state = self.preview_state(Self::slot_for(kind));
        let preview_key = row.preview_key.as_ref();
        let pinned = preview_state.pinned.as_deref() == Some(preview_key);
        let shown = preview_state.shown.as_ref().map(|pv| pv.key.as_str()) == Some(preview_key);
        let failed = row
            .workshop_id
            .filter(|_| kind == GridKind::Delta)
            .and_then(|wid| self.failed_items.get(&wid))
            .is_some();

        let base_bg = if pinned {
            p.wash_pinned
        } else if selected {
            p.wash_selected
        } else {
            p.wash_hover.opacity(0.0)
        };

        let mut el = h_flex()
            .id(ElementId::Name(format!("row-{}-{}", kind.slug(), row.key).into()))
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(p.border_subtle)
            .bg(base_bg)
            .when(!selected && !pinned, |el| el.hover(|s| s.bg(p.wash_hover)))
            // Change color washes in from the left edge, under the content.
            .when_some(row.change, |el, change| {
                // Grid rows sit in a square pane: no corner to follow.
                el.child(change_glow(change, if row.settled { 0.45 } else { 1.0 }, Corners::default()))
            })
            // The row in the preview pane gets a silver edge.
            .when(shown, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(2.))
                        .rounded_full()
                        .bg(p.silver),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hover_row(kind, src_idx, cx);
                }
            }))
            .on_click(cx.listener({
                let key = key.clone();
                move |this, ev: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count() >= 2 {
                        this.double_click_row(kind, key.as_ref(), locked, src_idx, cx);
                    } else {
                        this.click_row(kind, src_idx, cx);
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let key = key.clone();
                    move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(kind, key.to_string(), locked, ev.position, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener({
                let key = key.clone();
                move |this, ev: &MouseMoveEvent, _, cx| {
                    if ev.pressed_button == Some(MouseButton::Left)
                        && this.selections.get(kind).is_painting()
                    {
                        this.paint_check(kind, key.as_ref(), cx);
                    }
                }
            }))
            .children(
                kind.columns()
                    .iter()
                    .map(|&column| self.render_cell(kind, column, row, failed)),
            )
            .child(self.render_check_cell(kind, pos, row, selected, cx));

        if kind.draggable() {
            let payload = DraggedRows {
                from: kind,
                grabbed: key.to_string(),
                count: if selected { selection.len() } else { 1 },
                title: row.title.to_string(),
            };
            el = el.on_drag(payload, |drag: &DraggedRows, _, _, cx| cx.new(|_| drag.clone()));
        }

        match self.fx.flash_gen(key.as_ref()) {
            Some(generation) => {
                let base_alpha = base_bg.a;
                el.with_animation(
                    ElementId::Name(format!("row-flash-{generation}-{key}").into()),
                    Animation::new(Duration::from_millis(900)).with_easing(ease_out_quint()),
                    move |el, t| el.bg(hsla(0.0, 0.0, 1.0, base_alpha + 0.22 * (1.0 - t))),
                )
                .into_any_element()
            }
            None => el.into_any_element(),
        }
    }

    fn render_cell(&self, kind: GridKind, column: Column, row: &GridRow, failed: bool) -> Div {
        let p = palette();
        let muted_text = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(p.text_muted)
                .child(text)
        };
        let content: AnyElement = match column {
            Column::Change => match row.change {
                Some(kind) => change_icon(kind, px(16.)).into_any_element(),
                None => div().into_any_element(),
            },
            Column::Source => match row.source {
                Some(ModSource::Missing) => flat(icon::WARNING, px(14.), p.warning).into_any_element(),
                Some(ModSource::Local) => metal(icon::LOCAL, px(15.)).opacity(0.85).into_any_element(),
                Some(ModSource::Dlc) => metal(icon::DLC, px(15.)).opacity(0.85).into_any_element(),
                _ => metal(icon::WORKSHOP, px(15.)).opacity(0.85).into_any_element(),
            },
            Column::Pack => {
                if row.in_pack {
                    metal(icon::PACK, px(14.)).opacity(0.8).into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            Column::Title => h_flex()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(if row.settled || row.locked {
                            p.text_subtle
                        } else {
                            p.text
                        })
                        .child(row.title.clone()),
                )
                .when(row.has_warning, |el| {
                    el.child(flat(icon::WARNING, px(13.), p.warning))
                })
                .when(failed, |el| el.child(flat(icon::WARNING, px(13.), p.danger)))
                .into_any_element(),
            Column::Author => div()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(p.text_muted)
                .child(row.author.clone())
                .into_any_element(),
            Column::Safety => {
                if let Some(tier) = row.safety {
                    let report = row
                        .workshop_id
                        .and_then(|wid| self.safety_reports.get(&wid))
                        .cloned();
                    let cell_id = ElementId::Name(
                        format!("safety-cell-{}-{}", kind.slug(), row.key).into(),
                    );
                    div()
                        .id(cell_id)
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(render_safety_indicator(tier))
                        .when_some(report, |el, rep| {
                            el.tooltip(move |window, cx| {
                                render_safety_tooltip(&rep, window, cx)
                            })
                        })
                        .into_any_element()
                } else if row.eligible_for_safety && self.safety_scanning {
                    div()
                        .id(ElementId::Name(
                            format!("safety-scan-{}-{}", kind.slug(), row.key).into(),
                        ))
                        .text_xs()
                        .text_color(p.text_subtle)
                        .child("…")
                        .tooltip(|window, cx| {
                            Tooltip::new("Analyzing mod files and save references…")
                                .build(window, cx)
                        })
                        .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            Column::Size => muted_text(row.size.map(format_bytes).unwrap_or_default())
                .into_any_element(),
            Column::Updated => muted_text(row.updated.map(format_date).unwrap_or_default())
                .into_any_element(),
            Column::LoadOrder => div()
                .text_xs()
                .text_color(p.text_subtle)
                .child(row.load_order.map(|n| n.to_string()).unwrap_or_default())
                .into_any_element(),
            Column::Status => div()
                .text_xs()
                .text_color(if row.settled { p.text_subtle } else { p.text_muted })
                .child(if row.settled { "Settled" } else { "Pending" })
                .into_any_element(),
        };
        cell(column).child(content)
    }

    fn render_check_cell(
        &self,
        kind: GridKind,
        pos: usize,
        row: &GridRow,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cell = div()
            .w(px(CHECK_COLUMN_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center();
        if row.locked {
            return cell.into_any_element();
        }
        let state = if selected { CheckState::On } else { CheckState::Off };
        cell.id(ElementId::Name(format!("check-{}-{}", kind.slug(), row.key).into()))
            .cursor_pointer()
            .child(check_box(state, self.fx.toggle_gen(row.key.as_ref())))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    // Keep the press away from the row's click (pin) and drag handlers.
                    cx.stop_propagation();
                    this.press_check(kind, pos, ev.modifiers.shift, cx);
                }),
            )
            .into_any_element()
    }
}

/// Bold tier label with four progressive dots underneath (~2/3 row height, no pill),
/// ramping from green -> yellowish green -> light orange -> metallic red as dots fill up.
pub(crate) fn render_safety_indicator(tier: SafetyTier) -> impl IntoElement {
    let p = palette();
    let color = match tier {
        SafetyTier::Safe => p.safety_safe,
        SafetyTier::LikelySafe => p.safety_likely,
        SafetyTier::Risky => p.safety_risky,
        SafetyTier::Unsafe => p.safety_unsafe,
    };
    let filled = tier.filled_dots();

    v_flex()
        .h(px(25.))
        .items_center()
        .justify_center()
        .gap(px(3.))
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(12.))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .child(tier.label()),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(4.))
                .children((0..4).map(move |idx| {
                    let dot = div().size(px(4.5)).rounded_full();
                    if idx < filled {
                        if tier == SafetyTier::Unsafe {
                            dot.bg(metallic_red_fill())
                        } else {
                            dot.bg(color)
                        }
                    } else {
                        dot.bg(p.safety_dot_off)
                    }
                })),
        )
}

/// Rich hover tooltip explaining exactly why a mod received its removal safety tier.
fn render_safety_tooltip(
    report: &std::sync::Arc<SafetyReport>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let report = std::sync::Arc::clone(report);
    Tooltip::element(move |_, _| {
        let p = palette();
        let scope = match &report.checked_save {
            Some(name) => format!("Checked against {name}"),
            None => "Static analysis only".to_string(),
        };
        v_flex()
            .w(px(330.))
            .gap_2()
            .py_1()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(render_safety_indicator(report.tier))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(p.text_subtle)
                            .child(scope),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(relative(1.35))
                    .text_color(p.text)
                    .child(report.why.clone()),
            )
            .when(!report.evidence.is_empty(), |el| {
                el.child(div().h(px(1.)).bg(p.border_subtle)).child(
                    v_flex().gap_1().children(report.evidence.iter().map(move |item| {
                        let (dot_color, text_color) = match item.tone {
                            EvidenceTone::Good => (p.safety_safe, p.text_muted),
                            EvidenceTone::Note => (p.text_subtle, p.text_muted),
                            EvidenceTone::Warn => (p.safety_risky, p.text),
                            EvidenceTone::Danger => (p.safety_unsafe, p.text),
                        };
                        h_flex()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .mt(px(5.))
                                    .size(px(4.))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(relative(1.35))
                                    .text_color(text_color)
                                    .child(item.text.clone()),
                            )
                    })),
                )
            })
    })
    .build(window, cx)
}
