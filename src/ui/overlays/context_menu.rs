//! Right-click contextual menu for grid rows: Apply, Hide/Unhide, Disable/Re-enable,
//! Permanent Delete from Disk (on Disabled, leaving a rollbackable Recent block),
//! and Open on Steam Workshop.

use crate::app_meta::workshop_url;
use crate::platform::process::open_local_folder;
use crate::ui::app::ProgressionApp;
use crate::ui::state::{GridKind, Tone};
use crate::ui::theme::{Round, Shape, flat, icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const MENU_WIDTH: f32 = 236.;
const MARGIN: f32 = 8.;

type MenuActionFn =
    Box<dyn Fn(&mut ProgressionApp, &mut Window, &mut Context<ProgressionApp>) + 'static>;

struct MenuAction {
    id: &'static str,
    glyph: &'static str,
    label: String,
    enabled: bool,
    danger: bool,
    run: MenuActionFn,
}

enum MenuEntry {
    Item(MenuAction),
    Separator,
}

impl ProgressionApp {
    fn build_context_menu_grid_entries(&self, kind: GridKind) -> Vec<MenuEntry> {
        let selected_count = self.selections.get(kind).len();
        let count_suffix = |base: &str, count: usize| -> String {
            if count > 1 {
                format!("{base} ({count})")
            } else {
                base.to_string()
            }
        };
        let mut entries: Vec<MenuEntry> = Vec::new();
        let can_sync = self.guard_status.can_sync_steam() && !self.is_syncing();
        let can_edit = self.can_edit_config();

        match kind {
            GridKind::Delta => {
                let disableable = self.disableable_packages_in_selection(kind);
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-apply",
                    glyph: icon::DONE,
                    label: count_suffix("Apply", selected_count),
                    enabled: selected_count > 0 && can_sync,
                    danger: false,
                    run: Box::new(|this, _, cx| this.apply_selected(cx)),
                }));
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-hide",
                    glyph: icon::HIDE,
                    label: count_suffix("Hide", selected_count),
                    enabled: selected_count > 0 && !self.is_syncing(),
                    danger: false,
                    run: Box::new(|this, _, cx| this.act_on_selection(GridKind::Delta, cx)),
                }));
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-disable",
                    glyph: icon::DISABLED,
                    label: count_suffix("Disable", disableable.len()),
                    enabled: !disableable.is_empty() && can_edit,
                    danger: false,
                    run: Box::new(|this, _, cx| {
                        this.disable_selected_in_grid(GridKind::Delta, cx)
                    }),
                }));
            }
            GridKind::Hidden => {
                let disableable = self.disableable_packages_in_selection(kind);
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-unhide",
                    glyph: icon::UNHIDE,
                    label: count_suffix("Move back to Delta", selected_count),
                    enabled: selected_count > 0 && !self.is_syncing(),
                    danger: false,
                    run: Box::new(|this, _, cx| this.act_on_selection(GridKind::Hidden, cx)),
                }));
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-disable-hidden",
                    glyph: icon::DISABLED,
                    label: count_suffix("Disable", disableable.len()),
                    enabled: !disableable.is_empty() && can_edit,
                    danger: false,
                    run: Box::new(|this, _, cx| {
                        this.disable_selected_in_grid(GridKind::Hidden, cx)
                    }),
                }));
            }
            GridKind::Disabled => {
                let selected_rows_have_workshop = self
                    .grids
                    .get(GridKind::Disabled)
                    .rows
                    .iter()
                    .filter(|r| self.selections.get(GridKind::Disabled).contains(r.key.as_ref()))
                    .any(|r| r.workshop_id.is_some());
                let can_delete = selected_count > 0
                    && if selected_rows_have_workshop { can_sync } else { can_edit };
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-enable",
                    glyph: icon::ENABLE,
                    label: count_suffix("Re-enable", selected_count),
                    enabled: selected_count > 0 && can_edit,
                    danger: false,
                    run: Box::new(|this, _, cx| this.act_on_selection(GridKind::Disabled, cx)),
                }));
                entries.push(MenuEntry::Separator);
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-delete-disk",
                    glyph: icon::DELETE,
                    label: count_suffix("Delete permanently from disk", selected_count),
                    enabled: can_delete,
                    danger: true,
                    run: Box::new(|this, window, cx| {
                        this.request_permanent_delete_selected_disabled(window, cx)
                    }),
                }));
            }
            GridKind::Entire => {
                entries.push(MenuEntry::Item(MenuAction {
                    id: "ctx-disable-entire",
                    glyph: icon::DISABLED,
                    label: count_suffix("Disable", selected_count),
                    enabled: selected_count > 0 && can_edit,
                    danger: false,
                    run: Box::new(|this, _, cx| this.act_on_selection(GridKind::Entire, cx)),
                }));
            }
        }
        entries
    }

    fn append_context_menu_utilities(
        &self,
        kind: GridKind,
        clicked_key: &str,
        entries: &mut Vec<MenuEntry>,
    ) {
        let clicked_row = self.grids.get(kind).row_by_key(clicked_key);
        let clicked_wid = clicked_row.and_then(|r| r.workshop_id);
        let clicked_pkg = clicked_row.and_then(|r| r.package_id.clone());
        let clicked_folder = clicked_pkg
            .as_deref()
            .and_then(|pkg| self.local_index.by_package_id.get(pkg))
            .or_else(|| clicked_wid.and_then(|wid| self.local_index.by_workshop_id.get(&wid)))
            .map(|info| info.folder_path.clone())
            .filter(|p| p.is_dir());

        if clicked_folder.is_some() || clicked_wid.is_some() || clicked_pkg.is_some() {
            entries.push(MenuEntry::Separator);
        }
        if let Some(folder) = clicked_folder {
            entries.push(MenuEntry::Item(MenuAction {
                id: "ctx-open-folder",
                glyph: icon::LOCAL,
                label: "Open mod folder".into(),
                enabled: true,
                danger: false,
                run: Box::new(move |this, _, cx| {
                    if let Err(e) = open_local_folder(&folder) {
                        this.show_toast_and_wake(
                            format!("Could not open folder: {e}"),
                            Tone::Error,
                            false,
                            cx,
                        );
                    }
                }),
            }));
        }
        if let Some(wid) = clicked_wid {
            let url = workshop_url(wid);
            entries.push(MenuEntry::Item(MenuAction {
                id: "ctx-open-workshop",
                glyph: icon::EXTERNAL,
                label: "Open in Steam Workshop".into(),
                enabled: true,
                danger: false,
                run: Box::new(move |this, _, cx| {
                    this.open_workshop_or_external_url(&url, cx);
                }),
            }));
            entries.push(MenuEntry::Item(MenuAction {
                id: "ctx-copy-wid",
                glyph: icon::COPY,
                label: "Copy Workshop ID".into(),
                enabled: true,
                danger: false,
                run: Box::new(move |this, _, cx| {
                    let text = wid.to_string();
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    this.show_toast_and_wake(
                        format!("Copied Workshop ID {text}"),
                        Tone::Info,
                        false,
                        cx,
                    );
                }),
            }));
        }
        if let Some(pkg) = clicked_pkg {
            entries.push(MenuEntry::Item(MenuAction {
                id: "ctx-copy-pkg",
                glyph: icon::COPY,
                label: "Copy Package ID".into(),
                enabled: true,
                danger: false,
                run: Box::new(move |this, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(pkg.to_string()));
                    this.show_toast_and_wake(format!("Copied {pkg}"), Tone::Info, false, cx);
                }),
            }));
        }
    }

    pub(crate) fn render_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let mut entries = self.build_context_menu_grid_entries(menu.kind);
        self.append_context_menu_utilities(menu.kind, &menu.clicked_key, &mut entries);

        let est_height = entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item(_) => 34.0,
                MenuEntry::Separator => 9.0,
            })
            .sum::<f32>()
            + 12.0;

        let vp = window.viewport_size();
        let max_x = (f32::from(vp.width) - MENU_WIDTH - MARGIN).max(MARGIN);
        let max_y = (f32::from(vp.height) - est_height - MARGIN).max(MARGIN);
        let x = f32::from(menu.position.x).clamp(MARGIN, max_x);
        let y = f32::from(menu.position.y).clamp(MARGIN, max_y);

        let p = palette();
        let mut panel = v_flex()
            .id("context-menu-panel")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(MENU_WIDTH))
            .p_1()
            .round(Round::CARD)
            .bg(p.surface_raised)
            .border_1()
            .border_color(p.border_strong)
            .shadow_xl()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    panel = panel.child(div().h(px(1.)).my_1().mx_1().bg(p.border));
                }
                MenuEntry::Item(item) => {
                    let text_color = if !item.enabled {
                        p.text_subtle
                    } else if item.danger {
                        p.danger
                    } else {
                        p.text
                    };
                    let icon_el: AnyElement = if item.danger && item.enabled {
                        flat(item.glyph, px(14.), p.danger).into_any_element()
                    } else {
                        metal(item.glyph, px(14.))
                            .opacity(if item.enabled { 0.9 } else { 0.3 })
                            .into_any_element()
                    };
                    let run = item.run;
                    panel = panel.child(
                        h_flex()
                            .id(item.id)
                            .h(px(32.))
                            .px_2p5()
                            .gap_2()
                            .items_center()
                            .round(Round::ITEM)
                            .text_xs()
                            .font_weight(if item.danger {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(text_color)
                            .child(icon_el)
                            .child(div().flex_1().min_w_0().truncate().child(item.label))
                            .when(item.enabled, |el| {
                                el.cursor_pointer()
                                    .hover(|s| {
                                        if item.danger {
                                            s.bg(p.danger.opacity(0.14))
                                        } else {
                                            s.bg(p.wash_selected)
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.close_context_menu(cx);
                                        run(this, window, cx);
                                    }))
                            }),
                    );
                }
            }
        }

        Some(
            div()
                .id("context-menu-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.close_context_menu(cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.close_context_menu(cx);
                    }),
                )
                .child(panel.with_animation(
                    "context-menu-enter",
                    Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                    move |el, t| el.opacity(t).top(px(y + 4. * (1. - t))),
                ))
                .into_any_element(),
        )
    }
}
