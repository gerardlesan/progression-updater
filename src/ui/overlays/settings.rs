//! Settings: collection IDs and path overrides.

use super::ModalFrame;
use crate::autoload_mod;
use crate::config::{Config, EmptyDeltaView, ResolvedPaths};
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{icon, metal, metal_fill, metal_fill_hover, palette};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::{Path, PathBuf};

/// `libsteam_api.so` or `steam_api64.dll`, whichever this platform loads.
fn steam_api_label() -> &'static str {
    Path::new(crate::config::STEAM_API_REL[0])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Steamworks library")
}

/// The settings inputs, kept alive between openings so edits are not lost on Escape.
pub struct SettingsForm {
    collections: Entity<InputState>,
    mods_config: Entity<InputState>,
    workshop: Entity<InputState>,
    local_mods: Entity<InputState>,
    rimworld: Entity<InputState>,
    steam_so: Entity<InputState>,
    steam_bin: Entity<InputState>,
    pub(crate) empty_delta_view: EmptyDeltaView,
    pub(crate) empty_delta_menu_open: bool,
    pub(crate) auto_update_mods: bool,
}

fn input(
    placeholder: String,
    value: String,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

fn path_text(p: &Option<PathBuf>) -> String {
    p.as_ref().map(|x| x.display().to_string()).unwrap_or_default()
}

fn format_collection_ids(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
}

impl SettingsForm {
    pub fn new(config: &Config, paths: &ResolvedPaths, window: &mut Window, cx: &mut App) -> Self {
        let shown = |p: &std::path::Path| p.display().to_string();
        Self {
            collections: input(
                "Comma-separated collection IDs".into(),
                format_collection_ids(&config.collection_ids),
                window,
                cx,
            ),
            mods_config: input(
                shown(&paths.mods_config_path),
                path_text(&config.mods_config_path),
                window,
                cx,
            ),
            workshop: input(
                shown(&paths.workshop_content_dir),
                path_text(&config.workshop_content_dir),
                window,
                cx,
            ),
            local_mods: input(
                shown(&paths.local_mods_dir),
                path_text(&config.local_mods_dir),
                window,
                cx,
            ),
            rimworld: input(
                shown(&paths.rimworld_dir),
                path_text(&config.rimworld_dir),
                window,
                cx,
            ),
            steam_so: input(
                shown(&paths.steam_api_so_path),
                path_text(&config.steam_api_so_path),
                window,
                cx,
            ),
            steam_bin: input(
                paths.steam_bin.clone().into(),
                config.steam_bin.clone().unwrap_or_default(),
                window,
                cx,
            ),
            empty_delta_view: config.empty_delta_view,
            empty_delta_menu_open: false,
            auto_update_mods: config.auto_update_mods,
        }
    }

    pub fn sync_from_config(&mut self, config: &Config) {
        self.empty_delta_view = config.empty_delta_view;
        self.empty_delta_menu_open = false;
        self.auto_update_mods = config.auto_update_mods;
    }

    /// Reads the form into a config, or says what is wrong with it.
    pub fn read(&self, current_safety_save: Option<String>, cx: &App) -> Result<Config, String> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let path = |input: &Entity<InputState>| {
            let s = text(input);
            (!s.is_empty()).then(|| PathBuf::from(s))
        };
        let collection_ids: Vec<u64> = text(&self.collections)
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|tok| tok.trim().parse::<u64>().ok())
            .collect();
        if collection_ids.is_empty() {
            return Err("Enter at least one numeric Steam Workshop collection ID".into());
        }
        let steam_bin = text(&self.steam_bin);
        Ok(Config {
            collection_ids,
            mods_config_path: path(&self.mods_config),
            workshop_content_dir: path(&self.workshop),
            local_mods_dir: path(&self.local_mods),
            rimworld_dir: path(&self.rimworld),
            steam_api_so_path: path(&self.steam_so),
            steam_bin: (!steam_bin.is_empty()).then_some(steam_bin),
            safety_save: current_safety_save,
            empty_delta_view: self.empty_delta_view,
            auto_update_mods: self.auto_update_mods,
        })
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut App) {
        let defaults = Config::default();
        self.collections.update(cx, |s, cx| {
            s.set_value(format_collection_ids(&defaults.collection_ids), window, cx)
        });
        for input in [
            &self.mods_config,
            &self.workshop,
            &self.local_mods,
            &self.rimworld,
            &self.steam_so,
            &self.steam_bin,
        ] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.empty_delta_view = defaults.empty_delta_view;
        self.empty_delta_menu_open = false;
        self.auto_update_mods = defaults.auto_update_mods;
    }
}

impl ProgressionApp {
    pub(crate) fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let f = &self.settings;
        let field = |label: &'static str, hint: &'static str, input: &Entity<InputState>| {
            v_flex()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(label),
                        )
                        .child(div().text_xs().text_color(p.text_subtle).child(hint)),
                )
                .child(Input::new(input))
        };

        let row = |left: Div, right: Div| {
            h_flex()
                .gap_3()
                .items_start()
                .child(left.flex_1())
                .child(right.flex_1())
        };

        let selected_view = f.empty_delta_view;
        let menu_open = f.empty_delta_menu_open;
        let dropdown_field = v_flex()
            .relative()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child("When Delta is empty"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_subtle)
                            .child("Shown when everything is synced"),
                    ),
            )
            .child(
                h_flex()
                    .id("settings-empty-delta-trigger")
                    .h(px(32.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if menu_open { p.border_strong } else { p.border })
                    .bg(p.surface)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.surface_hover).border_color(p.border_strong))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.settings.empty_delta_menu_open =
                                !this.settings.empty_delta_menu_open;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text)
                            .truncate()
                            .child(selected_view.label()),
                    )
                    .child(
                        metal(
                            if menu_open {
                                icon::SORT_UP
                            } else {
                                icon::SORT_DOWN
                            },
                            px(13.),
                        )
                        .opacity(0.8),
                    ),
            );

        let dropdown_menu = menu_open.then(|| {
            v_flex()
                .id("settings-empty-delta-menu")
                .absolute()
                .top(px(144.))
                .left(px(16.))
                .right(px(16.))
                .p_1()
                .rounded(px(8.))
                .bg(p.surface_raised)
                .border_1()
                .border_color(p.border_strong)
                .shadow_xl()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(EmptyDeltaView::ALL.into_iter().map(|opt| {
                    let active = opt == selected_view;
                    h_flex()
                        .id(ElementId::Name(format!("settings-empty-opt-{opt:?}").into()))
                        .px_2p5()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.wash_selected))
                        .when(active, |el| el.bg(p.wash_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.empty_delta_view = opt;
                            this.settings.empty_delta_menu_open = false;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(14.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(active, |el| el.child(metal(icon::CHECK, px(12.)))),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(if active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active { p.text } else { p.text_muted })
                                        .child(opt.label()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(p.text_subtle)
                                        .child(opt.hint()),
                                ),
                        )
                }))
        });

        // Two-column layout fits all settings without needing a scrollbar while
        // keeping `overflow_y_scroll()` ready if more settings are added later.
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.settings.empty_delta_menu_open {
                        this.settings.empty_delta_menu_open = false;
                        cx.notify();
                    }
                }),
            )
            .child(
                v_flex()
                    .id("settings-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_3()
                    .child(field(
                        "Workshop collections",
                        "Sub-collections are included",
                        &f.collections,
                    ))
                    .child(dropdown_field)
                    .child(self.render_auto_update_setting(cx))
                    .child(row(
                        field("ModsConfig.xml", "Blank detects it", &f.mods_config),
                        field("Workshop content folder", "Blank detects it", &f.workshop),
                    ))
                    .child(row(
                        field("Local Mods folder", "Optional", &f.local_mods),
                        field("RimWorld folder", "Optional", &f.rimworld),
                    ))
                    .child(row(
                        field(steam_api_label(), "Optional", &f.steam_so),
                        field("Steam command", "Blank detects it", &f.steam_bin),
                    ))
                    .child(self.render_autoload_mod_setting(cx)),
            )
            .children(dropdown_menu)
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
                    .id("settings-reset")
                    .h(px(34.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .text_sm()
                    .text_color(p.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.wash_selected).text_color(p.text))
                    .child("Reset to defaults")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.settings.reset(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("settings-save")
                    .h(px(34.))
                    .px_4()
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.silver)
                    .bg(metal_fill())
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.on_silver)
                    .cursor_pointer()
                    .hover(|s| s.bg(metal_fill_hover()))
                    .child("Save")
                    .on_click(cx.listener(|this, _, window, cx| this.save_settings(window, cx))),
            )
            .into_any_element();

        self.modal_shell(
            ModalFrame {
                id: "settings",
                width: px(740.).into(),
                height: px(556.).into(),
                glyph: icon::SETTINGS,
                title: "Settings",
                subtitle: self.dirs.config_file().display().to_string(),
            },
            body,
            Some(footer),
            cx,
        )
    }

    /// The automatic mod updates toggle, plus the Steam launch option that
    /// extends them to launches from Steam's own library.
    fn render_auto_update_setting(&self, cx: &mut Context<Self>) -> Div {
        let p = palette();
        let on = self.settings.auto_update_mods;
        let wrapper = crate::mod_updates::wrapper_installed(&self.paths.steam_root);

        let toggle = h_flex()
            .id("settings-auto-update-toggle")
            .flex_none()
            .gap_2()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.settings.auto_update_mods = !this.settings.auto_update_mods;
                cx.notify();
            }))
            .child(crate::ui::widgets::check_box(
                if on {
                    crate::ui::widgets::CheckState::On
                } else {
                    crate::ui::widgets::CheckState::Off
                },
                None,
            ))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child("Keep mods updated automatically"),
            );

        let launch_option_btn = div()
            .id("settings-copy-launch-option")
            .h(px(30.))
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .rounded(px(7.))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.surface_raised)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text)
            .cursor_pointer()
            .hover(move |s| s.bg(p.surface_hover))
            .child(metal(icon::COPY, px(13.)))
            .child("Copy Steam launch option")
            .on_click(cx.listener(|this, _, _, cx| this.copy_launch_option(cx)));

        let launch_status = if wrapper {
            ("Set in Steam", p.add)
        } else {
            ("Not set in Steam", p.text_subtle)
        };

        v_flex()
            .mt_1()
            .p_3()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(toggle)
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_subtle)
                    .child(
                        "When on, outdated Workshop mods are updated when this app opens, when Steam starts, and before Launch RimWorld. Steam installs the newest stable RimWorld build at launch.",
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text)
                                            .child("Launches from Steam"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(launch_status.1)
                                            .child(launch_status.0),
                                    ),
                            )
                            .child(div().text_xs().text_color(p.text_subtle).child(
                                "Paste into Steam → RimWorld → Properties → Launch Options to also update mods when RimWorld starts from Steam.",
                            )),
                    )
                    .child(launch_option_btn),
            )
    }

    fn render_autoload_mod_setting(&self, cx: &mut Context<Self>) -> Div {
        let p = palette();
        let installed = self.autoload_mod_installed();
        let files_only = !installed && autoload_mod::has_mod_files(&self.paths);
        let can_edit = self.can_edit_config();

        let status_label = if installed {
            "Installed"
        } else if files_only {
            "Disabled in ModsConfig"
        } else {
            "Not installed"
        };
        let status_color = if installed { p.add } else { p.text_subtle };

        let description = if let Some(reason) = self.guard_status.block_reason_for_config() {
            reason
        } else if installed {
            "Adds a save picker to the Launch button (up arrow and right-click).".into()
        } else {
            "Installs a tiny local RimWorld mod (ProgressionUpdaterAutoload) to launch directly into a save without Dev Mode.".into()
        };

        let action_btn = if installed {
            div()
                .id("settings-autoload-uninstall")
                .h(px(30.))
                .px_3()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(px(7.))
                .border_1()
                .border_color(p.border)
                .bg(p.surface_raised)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_edit { p.text } else { p.text_subtle })
                .child(metal(icon::DELETE, px(13.)).when(!can_edit, |el| el.opacity(0.3)))
                .child("Uninstall")
                .when(can_edit, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(p.danger.opacity(0.14)).border_color(p.danger).text_color(p.danger))
                        .on_click(cx.listener(|this, _, _, cx| this.uninstall_autoload_mod(cx)))
                })
        } else {
            div()
                .id("settings-autoload-install")
                .h(px(30.))
                .px_3()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(px(7.))
                .border_1()
                .border_color(if can_edit { p.border_strong } else { p.border })
                .bg(p.surface_raised)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_edit { p.text } else { p.text_subtle })
                .child(metal(icon::SAVE, px(13.)).when(!can_edit, |el| el.opacity(0.3)))
                .child(if files_only { "Enable & Repair" } else { "Install" })
                .when(can_edit, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(p.surface_hover).border_color(p.border_strong))
                        .on_click(cx.listener(|this, _, _, cx| this.install_autoload_mod(cx)))
                })
        };

        h_flex()
            .mt_1()
            .p_3()
            .gap_3()
            .items_center()
            .justify_between()
            .rounded(px(8.))
            .border_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .child("Launch into save (helper mod)"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_color)
                                    .child(status_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_subtle)
                            .child(description),
                    ),
            )
            .child(action_btn)
    }
}
