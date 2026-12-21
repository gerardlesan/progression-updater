//! The strip above each tab's grid: what is in view or selected on the left,
//! the selection command plus undo and redo on the right.

use crate::safety::SaveSelection;
use crate::core::state_store::ChangeKind;
use crate::ui::app::{ProgressionApp, Redo, Undo};
use crate::ui::preview::format_bytes;
use crate::ui::state::GridKind;
use crate::ui::theme::{Round, Shape, icon, metal, palette};
use crate::ui::widgets::icon_button;
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;

/// The selection command a grid offers: icon, tooltip, and whether it edits ModsConfig.xml.
fn selection_command(kind: GridKind) -> (&'static str, &'static str, bool) {
    match kind {
        GridKind::Delta => (icon::HIDE, "Hide selected", false),
        GridKind::Hidden => (icon::UNHIDE, "Move selected back to Delta", false),
        GridKind::Disabled => (icon::ENABLE, "Re-enable selected", true),
        GridKind::Entire => (icon::DISABLED, "Disable selected", true),
    }
}

impl ProgressionApp {
    pub(super) fn render_grid_toolbar(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let selected = self.selections.get(kind).len();
        let summary = if selected > 0 {
            let label = if kind == GridKind::Delta {
                let selection = self.selections.get(kind);
                let dl_bytes: u64 = self
                    .grids
                    .get(kind)
                    .rows
                    .iter()
                    .filter(|r| {
                        r.change == Some(ChangeKind::Add) && selection.contains(r.key.as_ref())
                    })
                    .filter_map(|r| r.size)
                    .sum();
                if dl_bytes > 0 {
                    format!("{selected} selected · {} to download", format_bytes(dl_bytes))
                } else {
                    format!("{selected} selected")
                }
            } else {
                format!("{selected} selected")
            };
            div().text_sm().text_color(p.text).child(label)
        } else {
            div()
                .text_sm()
                .text_color(p.text_muted)
                .child(self.grid_summary(kind))
        };
        h_flex()
            .h(px(44.))
            .flex_none()
            .px_3()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(summary)
            .child(
                h_flex()
                    .items_center()
                    .gap_0p5()
                    .children(self.render_save_picker_button(kind, cx))
                    .child(self.render_selection_command(kind, cx))
                    .child(div().w(px(1.)).h(px(18.)).mx_1p5().bg(p.border))
                    .child(self.render_undo_redo(cx)),
            )
    }

    fn render_save_picker_button(
        &self,
        kind: GridKind,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !matches!(kind, GridKind::Delta | GridKind::Hidden) {
            return None;
        }
        let p = palette();
        let sel = SaveSelection::from_config_value(self.config.safety_save.as_deref());
        let label = if self.safety_scanning {
            "Scanning save…".to_string()
        } else {
            match sel {
                SaveSelection::StaticOnly => "Static only".to_string(),
                _ => match &self.safety_scanned_save {
                    Some(name) => name.strip_suffix(".rws").unwrap_or(name).to_string(),
                    None => "No save".to_string(),
                },
            }
        };
        let tip = match sel {
            SaveSelection::StaticOnly => {
                "Removal safety: static analysis only (click to pick a save)".to_string()
            }
            _ => match &self.safety_scanned_save {
                Some(name) => {
                    format!("Removal safety checked against {name} (click to switch save)")
                }
                None => "No .rws saves found (static analysis only)".to_string(),
            },
        };
        Some(
            h_flex()
                .items_center()
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("save-picker-btn-{}", kind.slug()).into()))
                        .h(px(26.))
                        .px_2()
                        .gap_1p5()
                        .items_center()
                        .round(Round::ITEM)
                        .border_1()
                        .border_color(if self.save_picker_pos.is_some() {
                            p.border_strong
                        } else {
                            p.border_subtle
                        })
                        .bg(p.surface)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.surface_hover).border_color(p.border))
                        .child(metal(icon::SAVE, px(12.)).opacity(0.8))
                        .child(
                            div()
                                .max_w(px(130.))
                                .truncate()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(label),
                        )
                        .child(metal(icon::SORT_DOWN, px(11.)).opacity(0.7))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if this.save_picker_pos.is_some() {
                                    this.save_picker_pos = None;
                                } else {
                                    this.save_picker_pos = Some(ev.position);
                                }
                                cx.notify();
                            }),
                        ),
                )
                .child(div().w(px(1.)).h(px(18.)).mx_1p5().bg(p.border)),
        )
    }

    pub(crate) fn render_selection_command(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let (glyph, tip, edits_config) = selection_command(kind);
        let has_selection = !self.selections.get(kind).is_empty();
        let allowed = !edits_config || self.can_edit_config();
        let tip = if edits_config && !allowed {
            format!("{tip} (close RimWorld and RimSort first)")
        } else {
            tip.to_string()
        };
        icon_button(
            ElementId::Name(format!("selection-command-{}", kind.slug()).into()),
            glyph,
            tip,
            None,
            has_selection && allowed,
        )
        .when(has_selection && allowed, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| this.act_on_selection(kind, cx)))
        })
    }

    pub(crate) fn render_undo_redo(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_undo = self.undo.can_undo();
        let can_redo = self.undo.can_redo();
        h_flex()
            .gap_0p5()
            .child(
                icon_button("undo", icon::UNDO, "Undo", Some(Box::new(Undo)), can_undo)
                    .when(can_undo, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.undo_last(cx)))
                    }),
            )
            .child(
                icon_button("redo", icon::REDO, "Redo", Some(Box::new(Redo)), can_redo)
                    .when(can_redo, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.redo_last(cx)))
                    }),
            )
    }

    fn grid_summary(&self, kind: GridKind) -> String {
        let s = &self.snapshot;
        match kind {
            GridKind::Delta => {
                let adds = s.pending.iter().filter(|c| c.kind == ChangeKind::Add).count();
                let removes = s.pending.len() - adds;
                format!("{adds} to add · {removes} to remove")
            }
            GridKind::Hidden => format!("{} set aside, never included in Apply", s.hidden.len()),
            GridKind::Disabled => format!("{} installed but inactive", s.disabled.len()),
            GridKind::Entire => format!("{} active mods", s.active.len()),
        }
    }
}

use gpui_kit::prelude::FluentBuilder as _;
