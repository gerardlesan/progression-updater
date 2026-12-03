//! A transient confirmation above the footer ("Hid 3 mods  ↶ Undo").

use crate::ui::app::{ProgressionApp, Undo};
use crate::ui::state::Tone;
use crate::ui::theme::{flat, icon, metal, palette};
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

impl ProgressionApp {
    pub(crate) fn render_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self.toast.as_ref()?;
        let p = palette();
        let glyph: AnyElement = match toast.tone {
            Tone::Success => metal(icon::DONE, px(16.)).into_any_element(),
            Tone::Info => metal(icon::UNDO, px(16.)).into_any_element(),
            Tone::Error => flat(icon::WARNING, px(16.), p.danger).into_any_element(),
        };
        let pill = h_flex()
            .id(("toast", toast.id as usize))
            .relative()
            .max_w(px(560.))
            .min_h(px(38.))
            .pl_3()
            .pr(px(if toast.undoable { 4. } else { 14. }))
            .py_1()
            .gap_2p5()
            .items_center()
            .rounded_full()
            .bg(p.surface_raised)
            .border_1()
            .border_color(if toast.tone == Tone::Error {
                p.danger.opacity(0.5)
            } else {
                p.border_strong
            })
            .shadow_lg()
            .occlude()
            .text_sm()
            .text_color(p.text)
            .child(glyph)
            .child(div().min_w_0().child(toast.text.clone()))
            .when(toast.undoable, |el| {
                el.child(
                    h_flex()
                        .id("toast-undo")
                        .h(px(30.))
                        .px_3()
                        .gap_1p5()
                        .items_center()
                        .rounded_full()
                        .bg(p.wash_selected)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.wash_drop))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(metal(icon::UNDO, px(13.)))
                        .child("Undo")
                        .tooltip(|window, cx| {
                            Tooltip::new("Undo")
                                .action(&Undo, Some(crate::ui::app::KEY_CONTEXT))
                                .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.undo_last(cx))),
                )
            })
            .with_animation(
                ("toast-in", toast.id as usize),
                Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
                |el, t| el.opacity(t).top(px(10. * (1. - t))),
            );

        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(78.))
                .justify_center()
                .child(pill)
                .into_any_element(),
        )
    }
}
