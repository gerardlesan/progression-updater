//! Settings: collection IDs and path overrides.

use super::ModalFrame;
use crate::config::{Config, ResolvedPaths};
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{icon, metal_fill, metal_fill_hover, palette};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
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
        }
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
        })
    }

    pub fn reset(&self, window: &mut Window, cx: &mut App) {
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

        // Two-column layout fits all settings without needing a scrollbar while
        // keeping `overflow_y_scroll()` ready if more settings are added later.
        let body = v_flex()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(field(
                "Workshop collections",
                "Sub-collections are included",
                &f.collections,
            ))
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
                height: px(416.).into(),
                glyph: icon::SETTINGS,
                title: "Settings",
                subtitle: self.dirs.config_file().display().to_string(),
            },
            body,
            Some(footer),
            cx,
        )
    }
}
