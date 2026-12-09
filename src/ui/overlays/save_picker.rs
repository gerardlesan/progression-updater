//! Floating dropdown menu for choosing which RimWorld `.rws` save file to
//! cross-reference for removal safety checks (or switching to static-only mode).

use crate::safety::SaveSelection;
use crate::ui::app::ProgressionApp;
use crate::ui::preview::format_bytes;
use crate::ui::theme::{Round, Shape, icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const PICKER_WIDTH: f32 = 264.;
const MARGIN: f32 = 8.;

impl ProgressionApp {
    pub(crate) fn render_save_picker_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let anchor = self.save_picker_pos?;
        let p = palette();
        let current = SaveSelection::from_config_value(self.config.safety_save.as_deref());

        let mut rows: Vec<AnyElement> = Vec::new();

        // 1. Auto (newest save)
        let is_auto = current == SaveSelection::AutoLatest;
        let auto_sub = self
            .safety_saves
            .first()
            .map(|s| s.display_name.clone())
            .unwrap_or_else(|| "no saves found".into());
        rows.push(
            picker_row(
                "save-pick-auto",
                "Auto (newest save)",
                Some(auto_sub),
                is_auto,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.set_safety_save(SaveSelection::AutoLatest, cx);
            }))
            .into_any_element(),
        );

        // 2. Static only (new colony)
        let is_static = current == SaveSelection::StaticOnly;
        rows.push(
            picker_row(
                "save-pick-static",
                "Static only",
                Some("New colony".into()),
                is_static,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.set_safety_save(SaveSelection::StaticOnly, cx);
            }))
            .into_any_element(),
        );

        // 3. Individual `.rws` saves (newest first)
        if !self.safety_saves.is_empty() {
            rows.push(
                div()
                    .h(px(1.))
                    .my_1()
                    .mx_1()
                    .bg(p.border)
                    .into_any_element(),
            );
            for (idx, save) in self.safety_saves.iter().take(12).enumerate() {
                let selected = matches!(&current, SaveSelection::Specific(n) if n == &save.file_name);
                let file_name = save.file_name.clone();
                rows.push(
                    picker_row(
                        ElementId::Name(format!("save-pick-{idx}").into()),
                        &save.display_name,
                        Some(format_bytes(save.size_bytes)),
                        selected,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_safety_save(SaveSelection::Specific(file_name.clone()), cx);
                    }))
                    .into_any_element(),
                );
            }
        }

        let est_height = (rows.len() as f32 * 32.0 + 16.0).min(380.0);
        let vp = window.viewport_size();
        let max_x = (f32::from(vp.width) - PICKER_WIDTH - MARGIN).max(MARGIN);
        let max_y = (f32::from(vp.height) - est_height - MARGIN).max(MARGIN);
        let x = (f32::from(anchor.x) - PICKER_WIDTH + 24.0).clamp(MARGIN, max_x);
        let y = (f32::from(anchor.y) + 12.0).clamp(MARGIN, max_y);

        // The list scrolls inside the padding, not the rounded frame itself:
        // rows cut off mid-scroll have square ends, which must stay clear of
        // the frame's curved corners.
        let panel = v_flex()
            .id("save-picker-panel")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(PICKER_WIDTH))
            .max_h(px(380.))
            .p(Round::CARD.clearance().max(px(4.)))
            .round(Round::CARD)
            .bg(p.surface_raised)
            .border_1()
            .border_color(p.border_strong)
            .shadow_xl()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                v_flex()
                    .id("save-picker-scroll")
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_subtle)
                            .child("REMOVAL SAFETY SAVE"),
                    )
                    .children(rows),
            );

        Some(
            div()
                .id("save-picker-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.save_picker_pos = None;
                        cx.notify();
                    }),
                )
                .child(panel.with_animation(
                    "save-picker-enter",
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    move |el, t| el.opacity(t).top(px(y + 4. * (1. - t))),
                ))
                .into_any_element(),
        )
    }
}

fn picker_row(
    id: impl Into<ElementId>,
    label: &str,
    sub: Option<String>,
    selected: bool,
) -> Stateful<Div> {
    let p = palette();
    h_flex()
        .id(id.into())
        .h(px(30.))
        .px_2()
        .gap_2()
        .items_center()
        .round(Round::ITEM)
        .cursor_pointer()
        .hover(move |s| s.bg(p.wash_selected))
        .when(selected, |el| el.bg(p.wash_hover))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |el| el.child(metal(icon::CHECK, px(12.)))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .font_weight(if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if selected { p.text } else { p.text_muted })
                .child(label.to_string()),
        )
        .when_some(sub, |el, right| {
            el.child(
                div()
                    .flex_none()
                    .max_w(px(90.))
                    .truncate()
                    .text_size(px(10.))
                    .text_color(p.text_subtle)
                    .child(right),
            )
        })
}
