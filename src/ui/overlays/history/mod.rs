//! Recent Additions/Removals: one compact block per Apply or rollback, newest
//! first. Select whole blocks or single mods and roll them back; rolled-back
//! mods return to Delta.

mod plan;

pub use plan::build_rollback_plan;

use super::ModalFrame;
use crate::state_store::{BlockKind, ChangeKind, UpdateBlock};
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{
    change_glow, change_icon, flat, icon, metal, metal_fill, metal_fill_hover, palette,
};
use crate::ui::widgets::{CheckState, check_box};
use chrono::Local;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let blocks = &self.history_store.blocks;

        let body = if blocks.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(metal(icon::RECENT, px(30.)).opacity(0.8))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .child("No updates yet"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Each Apply and rollback shows up here as a block you can undo"),
                )
                .into_any_element()
        } else {
            div()
                .id("history-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .flex_none()
                        .p_4()
                        .gap_4()
                        .children({
                            let mut cards = Vec::with_capacity(blocks.len());
                            for (i, block) in blocks.iter().enumerate() {
                                cards.push(self.render_history_block(i, block, cx).into_any_element());
                            }
                            cards
                        }),
                )
                .into_any_element()
        };

        let selected = self.history_selected.len();
        let can_rollback = selected > 0 && self.guard_status.can_sync_steam() && !self.is_syncing();
        let footer = h_flex()
            .flex_none()
            .px_4()
            .py(px(14.))
            .gap_4()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Rolling back runs the opposite Steam change and re-downloads deleted mods"),
            )
            .child(
                h_flex()
                    .id("rollback")
                    .h(px(34.))
                    .px_3p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .map(|el| {
                        if can_rollback {
                            el.bg(metal_fill())
                                .border_color(p.silver)
                                .text_color(p.on_silver)
                                .cursor_pointer()
                                .hover(|s| s.bg(metal_fill_hover()))
                                .child(flat(icon::ROLLBACK, px(15.), p.on_silver))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.rollback_selected(window, cx)
                                }))
                        } else {
                            el.bg(p.surface_raised)
                                .border_color(p.border)
                                .text_color(p.text_subtle)
                                .child(metal(icon::ROLLBACK, px(15.)).opacity(0.3))
                        }
                    })
                    .child(if selected > 0 {
                        format!("Roll back {selected}")
                    } else {
                        "Roll back".to_string()
                    }),
            )
            .into_any_element();

        self.modal_shell(
            ModalFrame {
                id: "history",
                width: px(760.).into(),
                height: relative(0.8).into(),
                glyph: icon::RECENT,
                title: "Recent Additions/Removals",
                subtitle: format!(
                    "{} update {}",
                    blocks.len(),
                    if blocks.len() == 1 { "block" } else { "blocks" }
                ),
            },
            body,
            Some(footer),
            cx,
        )
    }

    fn render_history_block(&self, index: usize, block: &UpdateBlock, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let block_id = block.id.clone();
        let open: Vec<u64> = block
            .items
            .iter()
            .filter(|i| !i.rolled_back)
            .map(|i| i.workshop_id)
            .collect();
        let chosen = self
            .history_selected
            .iter()
            .filter(|(bid, wid)| bid == &block_id && open.contains(wid))
            .count();
        let block_state = if !open.is_empty() && chosen == open.len() {
            CheckState::On
        } else if chosen > 0 {
            CheckState::Mixed
        } else {
            CheckState::Off
        };
        let adds = block.items.iter().filter(|i| i.action == ChangeKind::Add).count();
        let removes = block.items.len() - adds;
        let when = block
            .timestamp
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        let (glyph, kind_label) = match block.kind {
            BlockKind::Apply => (icon::DONE, "Applied"),
            BlockKind::Rollback => (icon::ROLLBACK, "Rolled back"),
            BlockKind::Delete => (icon::DELETE, "Deleted from disk"),
        };

        let header = h_flex()
            .flex_none()
            .w_full()
            .min_h(px(44.))
            .px_4()
            .py(px(10.))
            .gap_3()
            .items_center()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border_subtle)
            .child(metal(glyph, px(15.)))
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(kind_label),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(when),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .pr_1()
                    .items_center()
                    .text_xs()
                    .text_color(p.text_muted)
                    .when(adds > 0, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(change_icon(ChangeKind::Add, px(13.)))
                                .child(adds.to_string()),
                        )
                    })
                    .when(removes > 0, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(change_icon(ChangeKind::Remove, px(13.)))
                                .child(removes.to_string()),
                        )
                    }),
            )
            .child({
                let cell = div()
                    .id(("history-block-check", index))
                    .flex_none()
                    .w(px(36.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center();
                if block.pending_rollback_count() == 0 {
                    cell.tooltip(|window, cx| {
                        Tooltip::new("Everything in this block is rolled back").build(window, cx)
                    })
                } else {
                    let block_id = block_id.clone();
                    let open = open.clone();
                    cell.cursor_pointer()
                        .child(check_box(block_state, None))
                        .tooltip(|window, cx| Tooltip::new("Select the whole block").build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let all = open
                                .iter()
                                .all(|w| this.history_selected.contains(&(block_id.clone(), *w)));
                            for w in &open {
                                let key = (block_id.clone(), *w);
                                if all {
                                    this.history_selected.remove(&key);
                                } else {
                                    this.history_selected.insert(key);
                                }
                            }
                            cx.notify();
                        }))
                }
            });

        v_flex()
            .w_full()
            .flex_none()
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.canvas)
            .overflow_hidden()
            .child(header)
            .child(
                v_flex()
                    .w_full()
                    .flex_none()
                    .children(block.items.iter().enumerate().map(|(i, item)| {
                        let key = (block_id.clone(), item.workshop_id);
                        let checked = self.history_selected.contains(&key);
                        h_flex()
                            .id(ElementId::Name(format!("history-item-{}-{i}", block.id).into()))
                            .relative()
                            .flex_none()
                            .w_full()
                            .min_h(px(38.))
                            .px_4()
                            .py_2()
                            .gap_3()
                            .items_center()
                            .when(i > 0, |el| el.border_t_1().border_color(p.border_subtle))
                            .when(checked, |el| el.bg(p.wash_selected))
                            .child(change_glow(item.action, if item.rolled_back { 0.35 } else { 1.0 }))
                            .child(
                                change_icon(item.action, px(15.))
                                    .opacity(if item.rolled_back { 0.35 } else { 1.0 }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(if item.rolled_back { p.text_subtle } else { p.text })
                                    .when(item.rolled_back, |el| el.line_through())
                                    .child(item.title.clone()),
                            )
                            .map(|el| {
                                if item.rolled_back {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .w(px(36.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(metal(icon::ROLLBACK, px(13.)).opacity(0.45)),
                                    )
                                } else {
                                    el.hover(|s| s.bg(p.wash_hover))
                                        .cursor_pointer()
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(px(36.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(check_box(
                                                    if checked { CheckState::On } else { CheckState::Off },
                                                    None,
                                                )),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !this.history_selected.remove(&key) {
                                                this.history_selected.insert(key.clone());
                                            }
                                            cx.notify();
                                        }))
                                }
                            })
                    })),
            )
    }
}
