//! Floating popover menu above the Launch button for booting RimWorld directly
//! into a chosen `.rws` save file via the local autoload helper mod.

use crate::safety::{SaveFileInfo, SaveSelection};
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{Round, Shape, icon, metal, palette};
use chrono::{DateTime, Datelike, Local, Utc};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const MENU_WIDTH: f32 = 252.;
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

fn format_save_time_at(modified_unix: i64, now_local: DateTime<Local>) -> Option<String> {
    if modified_unix <= 0 {
        return None;
    }
    let dt = DateTime::<Utc>::from_timestamp(modified_unix, 0)?.with_timezone(&Local);
    let today = now_local.date_naive();
    let date = dt.date_naive();
    if date == today {
        Some(format!("Today {}", dt.format("%H:%M")))
    } else if today.pred_opt() == Some(date) {
        Some(format!("Yesterday {}", dt.format("%H:%M")))
    } else if date.year() == today.year() {
        Some(dt.format("%b %d, %H:%M").to_string())
    } else {
        Some(dt.format("%Y-%m-%d %H:%M").to_string())
    }
}

/// Orders saves for the Launch-into-save menu in ascending recency so the
/// primary save (the latest `.rws` by default, or the pinned safety save when
/// one is selected) sits at the very bottom, closest to the Launch button.
fn ordered_launch_saves(
    saves: &[SaveFileInfo],
    safety_selection: &SaveSelection,
    now_local: DateTime<Local>,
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

    // Collect the other saves newest-first up to the cap, then reverse them so
    // they run oldest-at-top to newest-at-bottom above the primary entry.
    let max_others = MAX_SAVES_SHOWN.saturating_sub(1);
    let mut others: Vec<LaunchSaveEntry> = saves
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx != primary_idx)
        .take(max_others)
        .map(|(_, save)| LaunchSaveEntry {
            file_name: save.file_name.clone(),
            display_name: save.display_name.clone(),
            sub_label: format_save_time_at(save.modified_unix, now_local).unwrap_or_default(),
            is_primary: false,
        })
        .collect();
    others.reverse();

    let primary = &saves[primary_idx];
    let prefix = if primary_idx == 0 { "Latest" } else { "Safety" };
    let primary_sub = match format_save_time_at(primary.modified_unix, now_local) {
        Some(ts) => format!("{prefix} · {ts}"),
        None => prefix.into(),
    };
    others.push(LaunchSaveEntry {
        file_name: primary.file_name.clone(),
        display_name: primary.display_name.clone(),
        sub_label: primary_sub,
        is_primary: true,
    });

    others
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
        let entries = ordered_launch_saves(&self.safety_saves, &current, Local::now());

        let render_row = |idx: usize, entry: LaunchSaveEntry, cx: &mut Context<Self>| -> AnyElement {
            let save_name = entry.display_name.clone();
            let glyph = if entry.is_primary {
                icon::PLAY
            } else {
                icon::SAVE
            };
            h_flex()
                .id(ElementId::Name(format!("launch-save-{idx}").into()))
                .h(px(30.))
                .px_2()
                .gap_2()
                .items_center()
                .round(Round::ITEM)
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
                        .max_w(px(124.))
                        .truncate()
                        .text_size(px(10.))
                        .text_color(p.text_subtle)
                        .child(entry.sub_label),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.launch_game_into_save(save_name.clone(), cx);
                }))
                .into_any_element()
        };

        let mut panel = v_flex()
            .id("launch-save-menu-panel")
            .absolute()
            .right(px(MENU_RIGHT_PX))
            .bottom(px(MENU_BOTTOM_PX))
            .w(px(MENU_WIDTH))
            .p_1()
            .round(Round::CARD)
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
            );

        if entries.is_empty() {
            panel = panel.child(
                div()
                    .px_2p5()
                    .py_2()
                    .text_xs()
                    .text_color(p.text_subtle)
                    .child("No RimWorld saves found"),
            );
        } else {
            let mut entries = entries;
            let primary = entries.pop().unwrap();
            let primary_idx = entries.len();
            if !entries.is_empty() {
                let older_rows: Vec<AnyElement> = entries
                    .into_iter()
                    .enumerate()
                    .map(|(idx, entry)| render_row(idx, entry, cx))
                    .collect();
                panel = panel
                    .child(
                        v_flex()
                            .id("launch-save-menu-older")
                            .max_h(px(300.))
                            .overflow_y_scroll()
                            .children(older_rows),
                    )
                    .child(div().h(px(1.)).my_1().mx_1().bg(p.border));
            }
            panel = panel.child(render_row(primary_idx, primary, cx));
        }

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
    fn auto_latest_puts_newest_save_at_bottom_with_save_times() {
        let now = DateTime::<Utc>::from_timestamp(1_765_000_000, 0)
            .unwrap()
            .with_timezone(&Local);
        let saves = vec![
            mk_save("ColonyNew", 2048, 1_764_999_000),
            mk_save("ColonyMid", 1024, 1_764_900_000),
            mk_save("ColonyOld", 512, 1_764_800_000),
        ];
        let ordered = ordered_launch_saves(&saves, &SaveSelection::AutoLatest, now);
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].display_name, "ColonyOld");
        assert!(!ordered[0].is_primary);
        assert!(!ordered[0].sub_label.is_empty());
        assert_eq!(ordered[1].display_name, "ColonyMid");
        assert!(!ordered[1].is_primary);
        assert_eq!(ordered[2].display_name, "ColonyNew");
        assert!(ordered[2].is_primary);
        assert!(ordered[2].sub_label.starts_with("Latest · "));
    }

    #[::core::prelude::v1::test]
    fn pinned_safety_save_is_promoted_to_bottom() {
        let now = DateTime::<Utc>::from_timestamp(1_765_000_000, 0)
            .unwrap()
            .with_timezone(&Local);
        let saves = vec![
            mk_save("ColonyNew", 2048, 1_764_999_000),
            mk_save("ColonyMid", 1024, 1_764_900_000),
            mk_save("ColonyOld", 512, 1_764_800_000),
        ];
        let ordered = ordered_launch_saves(
            &saves,
            &SaveSelection::Specific("ColonyMid.rws".into()),
            now,
        );
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].display_name, "ColonyOld");
        assert_eq!(ordered[1].display_name, "ColonyNew");
        assert_eq!(ordered[2].display_name, "ColonyMid");
        assert!(ordered[2].is_primary);
        assert!(ordered[2].sub_label.starts_with("Safety · "));
    }

    #[::core::prelude::v1::test]
    fn empty_saves_returns_empty() {
        assert!(ordered_launch_saves(&[], &SaveSelection::AutoLatest, Local::now()).is_empty());
    }
}
