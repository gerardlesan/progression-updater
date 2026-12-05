//! Floating popover menu above the Launch button for booting RimWorld directly
//! into a chosen `.rws` save file via the local autoload helper mod.

use crate::safety::{SaveFileInfo, SaveSelection};
use crate::ui::app::ProgressionApp;
use crate::ui::preview::format_bytes;
use crate::ui::theme::{icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const MENU_WIDTH: f32 = 276.;
const MAX_SAVES_SHOWN: usize = 15;
const MENU_BOTTOM_PX: f32 = 58.;
const MENU_RIGHT_PX: f32 = 16.;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchSaveEntry {
    file_name: String,
    display_name: String,
    sub_label: String,
    is_primary: bool,
}

/// Orders saves for the Launch-into-save menu: the first item is the save used
/// by removal safety (the latest `.rws` by default, or the pinned safety save
/// when one is selected), followed by the remaining saves newest-first.
fn ordered_launch_saves(
    saves: &[SaveFileInfo],
    safety_selection: &SaveSelection,
) -> Vec<LaunchSaveEntry> {
    if saves.is_empty() {
        return Vec::new();
    }

    let primary_idx = match safety_selection {
        SaveSelection::Specific(name) => saves
            .iter()
            .position(|s| s.file_name == *name)
            .unwrap_or(0),
        SaveSelection::AutoLatest | SaveSelection::StaticOnly => 0,
    };

    let mut out = Vec::with_capacity(saves.len().min(MAX_SAVES_SHOWN));
    let primary = &saves[primary_idx];
    out.push(LaunchSaveEntry {
        file_name: primary.file_name.clone(),
        display_name: primary.display_name.clone(),
        sub_label: if primary_idx == 0 {
            "Latest".into()
        } else {
            "Safety save".into()
        },
        is_primary: true,
    });

    for (idx, save) in saves.iter().enumerate() {
        if idx == primary_idx {
            continue;
        }
        if out.len() >= MAX_SAVES_SHOWN {
            break;
        }
        out.push(LaunchSaveEntry {
            file_name: save.file_name.clone(),
            display_name: save.display_name.clone(),
            sub_label: format_bytes(save.size_bytes),
            is_primary: false,
        });
    }

    out
}

impl ProgressionApp {
    pub(crate) fn render_launch_save_menu(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.launch_save_menu_open || !self.autoload_mod_installed() {
            return None;
        }
        let p = palette();
        let current = SaveSelection::from_config_value(self.config.safety_save.as_deref());
        let entries = ordered_launch_saves(&self.safety_saves, &current);

        let mut rows: Vec<AnyElement> = Vec::new();
        if entries.is_empty() {
            rows.push(
                div()
                    .px_2p5()
                    .py_2()
                    .text_xs()
                    .text_color(p.text_subtle)
                    .child("No RimWorld saves found")
                    .into_any_element(),
            );
        } else {
            for (idx, entry) in entries.into_iter().enumerate() {
                if idx == 1 {
                    rows.push(
                        div()
                            .h(px(1.))
                            .my_1()
                            .mx_1()
                            .bg(p.border)
                            .into_any_element(),
                    );
                }
                let save_name = entry.display_name.clone();
                let glyph = if entry.is_primary {
                    icon::PLAY
                } else {
                    icon::SAVE
                };
                rows.push(
                    h_flex()
                        .id(ElementId::Name(format!("launch-save-{idx}").into()))
                        .h(px(30.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.wash_selected))
                        .when(entry.is_primary, |el| el.bg(p.wash_hover))
                        .child(
                            div()
                                .w(px(14.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    metal(glyph, px(12.))
                                        .when(!entry.is_primary, |el| el.opacity(0.65)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(if entry.is_primary {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if entry.is_primary { p.text } else { p.text_muted })
                                .child(entry.display_name),
                        )
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(80.))
                                .truncate()
                                .text_size(px(10.))
                                .text_color(p.text_subtle)
                                .child(entry.sub_label),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.launch_game_into_save(save_name.clone(), cx);
                        }))
                        .into_any_element(),
                );
            }
        }

        let panel = v_flex()
            .id("launch-save-menu-panel")
            .absolute()
            .right(px(MENU_RIGHT_PX))
            .bottom(px(MENU_BOTTOM_PX))
            .w(px(MENU_WIDTH))
            .max_h(px(360.))
            .overflow_y_scroll()
            .p_1()
            .rounded(px(10.))
            .bg(p.surface_raised)
            .border_1()
            .border_color(p.border_strong)
            .shadow_xl()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_2p5()
                    .py_1()
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_subtle)
                    .child("LAUNCH INTO SAVE"),
            )
            .children(rows);

        Some(
            div()
                .id("launch-save-menu-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.launch_save_menu_open = false;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.launch_save_menu_open = false;
                        cx.notify();
                    }),
                )
                .child(panel.with_animation(
                    "launch-save-menu-enter",
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    move |el, t| el.opacity(t).bottom(px(MENU_BOTTOM_PX - 4. * (1. - t))),
                ))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn mk_save(name: &str, size: u64, mtime: i64) -> SaveFileInfo {
        SaveFileInfo {
            file_name: format!("{name}.rws"),
            display_name: name.into(),
            path: PathBuf::from(format!("/saves/{name}.rws")),
            size_bytes: size,
            modified_unix: mtime,
        }
    }

    #[::core::prelude::v1::test]
    fn auto_latest_puts_newest_save_first_without_duplicates() {
        let saves = vec![
            mk_save("ColonyNew", 2048, 300),
            mk_save("ColonyMid", 1024, 200),
            mk_save("ColonyOld", 512, 100),
        ];
        let ordered = ordered_launch_saves(&saves, &SaveSelection::AutoLatest);
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].display_name, "ColonyNew");
        assert!(ordered[0].is_primary);
        assert_eq!(ordered[0].sub_label, "Latest");
        assert_eq!(ordered[1].display_name, "ColonyMid");
        assert!(!ordered[1].is_primary);
        assert_eq!(ordered[2].display_name, "ColonyOld");
    }

    #[::core::prelude::v1::test]
    fn pinned_safety_save_is_promoted_to_first_item() {
        let saves = vec![
            mk_save("ColonyNew", 2048, 300),
            mk_save("ColonyMid", 1024, 200),
            mk_save("ColonyOld", 512, 100),
        ];
        let ordered =
            ordered_launch_saves(&saves, &SaveSelection::Specific("ColonyMid.rws".into()));
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].display_name, "ColonyMid");
        assert!(ordered[0].is_primary);
        assert_eq!(ordered[0].sub_label, "Safety save");
        assert_eq!(ordered[1].display_name, "ColonyNew");
        assert_eq!(ordered[2].display_name, "ColonyOld");
    }

    #[::core::prelude::v1::test]
    fn empty_saves_returns_empty() {
        assert!(ordered_launch_saves(&[], &SaveSelection::AutoLatest).is_empty());
    }
}
