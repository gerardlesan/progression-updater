//! Confirmation popup before permanently deleting disabled mods from disk.
//! Distinguishes Workshop mods (rollbackable via Recent) from Local mods
//! (permanently removed from `RimWorld/Mods/` with no rollback).

use super::ModalFrame;
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{flat, icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_confirm_delete(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let targets = &self.pending_delete;
        let total = targets.len();
        let local_count = targets.iter().filter(|t| t.workshop_id.is_none()).count();
        let workshop_count = total - local_count;

        let summary = match (workshop_count, local_count) {
            (w, 0) => format!(
                "{w} Workshop {} will be unsubscribed and deleted from disk. You can re-download {} later from Recent.",
                if w == 1 { "mod" } else { "mods" },
                if w == 1 { "it" } else { "them" },
            ),
            (0, l) => format!(
                "{l} local {} will be permanently deleted from RimWorld/Mods.",
                if l == 1 { "mod" } else { "mods" },
            ),
            (w, l) => format!(
                "{w} Workshop {} (re-downloadable from Recent) and {l} local {} will be deleted from disk.",
                if w == 1 { "mod" } else { "mods" },
                if l == 1 { "mod" } else { "mods" },
            ),
        };

        let local_warning = (local_count > 0).then(|| {
            h_flex()
                .gap_2()
                .p_3()
                .rounded(px(8.))
                .bg(p.danger.opacity(0.12))
                .border_1()
                .border_color(p.danger.opacity(0.35))
                .items_start()
                .child(flat(icon::WARNING, px(14.), p.danger).mt(px(2.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(p.danger)
                        .child(if local_count == 1 {
                            "Local mod deletion is permanent and cannot be rolled back."
                        } else {
                            "Local mod deletions are permanent and cannot be rolled back."
                        }),
                )
        });

        let list = v_flex()
            .id("confirm-delete-list")
            .max_h(px(190.))
            .overflow_y_scroll()
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .children(targets.iter().enumerate().map(|(i, target)| {
                let is_local = target.workshop_id.is_none();
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .when(i > 0, |el| el.border_t_1().border_color(p.border_subtle))
                    .child(
                        metal(if is_local { icon::LOCAL } else { icon::WORKSHOP }, px(13.))
                            .opacity(0.8),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.text)
                            .child(target.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(if is_local { p.danger } else { p.text_subtle })
                            .child(if is_local { "Local · permanent" } else { "Workshop" }),
                    )
            }));

        let body = v_flex()
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(p.text_muted)
                    .line_height(relative(1.45))
                    .child(summary),
            )
            .children(local_warning)
            .child(list)
            .into_any_element();

        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .justify_end()
            .border_t_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(
                div()
                    .id("confirm-delete-cancel")
                    .h(px(34.))
                    .px_3p5()
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .text_sm()
                    .text_color(p.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.wash_selected).text_color(p.text))
                    .child("Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
            )
            .child(
                h_flex()
                    .id("confirm-delete-ok")
                    .h(px(34.))
                    .px_3p5()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.danger.opacity(0.6))
                    .bg(p.danger.opacity(0.18))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.danger)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.danger.opacity(0.28)))
                    .child(flat(icon::DELETE, px(14.), p.danger))
                    .child(if total == 1 {
                        "Delete permanently".to_string()
                    } else {
                        format!("Delete {total} permanently")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm_permanent_delete(window, cx)
                    })),
            )
            .into_any_element();

        let height = if local_count > 0 { 410. } else { 355. };
        self.modal_shell(
            ModalFrame {
                id: "confirm-delete",
                width: px(500.).into(),
                height: px(height).into(),
                glyph: icon::DELETE,
                title: "Delete permanently from disk?",
                subtitle: format!(
                    "{total} disabled {} selected",
                    if total == 1 { "mod" } else { "mods" }
                ),
            },
            body,
            Some(footer),
            cx,
        )
    }
}
