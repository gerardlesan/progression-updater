use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, hsla, rgb};

/// Dark-only palette anchored on deep obsidian-violet surfaces and a pinkish-purple accent.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub canvas: Hsla,
    pub surface: Hsla,
    pub surface_elevated: Hsla,
    pub surface_hover: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,

    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_subtle: Hsla,

    // Pinkish-purple brand accent (orchid / fuchsia-violet)
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    pub accent_soft: Hsla,
    pub accent_border: Hsla,
    pub accent_fg: Hsla,

    // Semantic change markers
    pub add: Hsla,
    pub add_bg: Hsla,
    pub add_border: Hsla,

    pub remove: Hsla,
    pub remove_bg: Hsla,
    pub remove_border: Hsla,

    pub warning: Hsla,
    pub warning_bg: Hsla,
    pub warning_border: Hsla,
}

pub fn palette() -> Palette {
    Palette {
        canvas: rgb(0x0c0a13).into(),
        surface: rgb(0x13101e).into(),
        surface_elevated: rgb(0x1a1529).into(),
        surface_hover: rgb(0x231c36).into(),
        border: rgb(0x2e2545).into(),
        border_subtle: rgb(0x221b34).into(),

        text: rgb(0xf4effa).into(),
        text_muted: rgb(0xa79bb8).into(),
        text_subtle: rgb(0x746888).into(),

        // Vivid pinkish-purple accent
        accent: rgb(0xd946ef).into(),
        accent_hover: rgb(0xe879f9).into(),
        accent_active: rgb(0xc026d3).into(),
        accent_soft: hsla(292.0 / 360.0, 0.84, 0.60, 0.16),
        accent_border: hsla(292.0 / 360.0, 0.84, 0.66, 0.45),
        accent_fg: rgb(0x14071a).into(),

        add: rgb(0x4ade80).into(),
        add_bg: hsla(142.0 / 360.0, 0.71, 0.45, 0.14),
        add_border: hsla(142.0 / 360.0, 0.71, 0.45, 0.35),

        remove: rgb(0xf87171).into(),
        remove_bg: hsla(0.0, 0.84, 0.60, 0.14),
        remove_border: hsla(0.0, 0.84, 0.60, 0.35),

        warning: rgb(0xfbbf24).into(),
        warning_bg: hsla(38.0 / 360.0, 0.92, 0.50, 0.14),
        warning_border: hsla(38.0 / 360.0, 0.92, 0.50, 0.38),
    }
}

/// Applies our dark-only pinkish-purple theme to GPUI Component's global Theme.
pub fn apply_dark_pinkish_purple_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let p = palette();
    let theme = Theme::global_mut(cx);

    theme.colors.background = p.canvas;
    theme.colors.foreground = p.text;
    theme.colors.border = p.border;
    theme.colors.muted = p.surface_elevated;
    theme.colors.muted_foreground = p.text_muted;
    theme.colors.popover = p.surface_elevated;
    theme.colors.popover_foreground = p.text;
    theme.colors.secondary = p.surface_elevated;
    theme.colors.secondary_hover = p.surface_hover;
    theme.colors.secondary_active = p.border;
    theme.colors.secondary_foreground = p.text;

    theme.colors.primary = p.accent;
    theme.colors.primary_hover = p.accent_hover;
    theme.colors.primary_active = p.accent_active;
    theme.colors.primary_foreground = p.accent_fg;

    theme.colors.button_primary = p.accent;
    theme.colors.button_primary_hover = p.accent_hover;
    theme.colors.button_primary_active = p.accent_active;
    theme.colors.button_primary_foreground = p.accent_fg;

    theme.colors.accent = p.accent_soft;
    theme.colors.accent_foreground = p.accent_hover;
    theme.colors.ring = p.accent;
    theme.colors.input = p.border;

    theme.colors.list = p.surface;
    theme.colors.list_even = p.surface;
    theme.colors.list_hover = p.surface_hover;
    theme.colors.list_active = p.accent_soft;
    theme.colors.list_active_border = p.accent;
    theme.colors.list_head = p.surface_elevated;

    theme.colors.success = p.add;
    theme.colors.danger = p.remove;
    theme.colors.warning = p.warning;
    theme.colors.scrollbar = hsla(0.0, 0.0, 0.0, 0.0);
    theme.colors.scrollbar_thumb = hsla(292.0 / 360.0, 0.35, 0.55, 0.30);
    theme.colors.scrollbar_thumb_hover = hsla(292.0 / 360.0, 0.65, 0.65, 0.55);
}
