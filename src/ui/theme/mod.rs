//! Metallic dark theme: palette, GPUI Kit theme wiring, and the icon set.

mod icons;
pub(crate) mod palette;
mod shape;

pub use icons::{MetalAssets, flat, logo, metal};
pub use palette::{
    chrome_fill, graphite_fill, metal_fill, metal_fill_hover, metallic_red_fill, palette,
    progress_fill,
};
pub use shape::{Round, Shape, Sides, sweep_band, sweep_to};

use crate::core::state_store::ChangeKind;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{
    App, Corners, Div, ParentElement, Pixels, Styled, Svg, div, hsla, linear_color_stop,
    linear_gradient, px,
};

/// Green plus or red minus: the marker for an addition or a removal.
pub fn change_icon(kind: ChangeKind, size: Pixels) -> Svg {
    let p = palette();
    match kind {
        ChangeKind::Add => flat(icon::ADD, size, p.add),
        ChangeKind::Remove => flat(icon::REMOVE, size, p.remove),
    }
}

/// How far the change glow reaches into a row: past the marker and the first
/// few characters of the title.
pub const CHANGE_GLOW_WIDTH: f32 = 112.;

/// A soft wash of the change color from the row's left edge, fading out just
/// past the first characters. GPUI gradients have two stops, so the eased
/// falloff is two stacked fades: a short strong one over a long faint one.
/// `strength` scales it (1.0 normal, lower for settled or rolled-back rows).
/// `corners` are the row's own radii (from [`Round::flush`]; zero for a row
/// that touches no rounded corner): the wash starts at the row's left edge,
/// so it must follow the row's left corners.
pub fn change_glow(kind: ChangeKind, strength: f32, corners: Corners<Pixels>) -> Div {
    let p = palette();
    let color = match kind {
        ChangeKind::Add => p.add,
        ChangeKind::Remove => p.remove,
    };
    let fade = |alpha: f32, width: f32| {
        div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(px(width))
            // Its right end is fully transparent, so the row's right radii
            // change nothing there.
            .corners(corners)
            .bg(linear_gradient(
                90.,
                linear_color_stop(color.opacity(alpha * strength), 0.0),
                linear_color_stop(color.opacity(0.0), 1.0),
            ))
    };
    div()
        .absolute()
        .inset_0()
        .child(fade(0.10, CHANGE_GLOW_WIDTH))
        .child(fade(0.16, CHANGE_GLOW_WIDTH * 0.55))
}

/// Lucide icon names used by the interface.
pub mod icon {
    pub const ADD: &str = "plus";
    pub const REMOVE: &str = "minus";
    pub const DELTA: &str = "git-compare-arrows";
    pub const HIDE: &str = "eye-off";
    pub const UNHIDE: &str = "eye";
    pub const DISABLED: &str = "power-off";
    pub const ENABLE: &str = "power";
    pub const UNDO: &str = "undo-2";
    pub const REDO: &str = "redo-2";
    pub const LIST: &str = "rows-3";
    pub const RECENT: &str = "clock";
    pub const ROLLBACK: &str = "rotate-ccw";
    pub const PLAY: &str = "play";
    pub const REFRESH: &str = "refresh-cw";
    pub const SETTINGS: &str = "settings-2";
    pub const DELETE: &str = "trash";
    pub const EXTERNAL: &str = "external-link";
    pub const WARNING: &str = "triangle-alert";
    pub const SIZE: &str = "hard-drive";
    pub const CALENDAR: &str = "calendar";
    pub const SUBSCRIBERS: &str = "users";
    pub const AUTHOR: &str = "user-round";
    pub const VERSIONS: &str = "tag";
    pub const ID: &str = "hash";
    pub const WORKSHOP: &str = "package";
    pub const LOCAL: &str = "folder-open";
    pub const DLC: &str = "box";
    pub const PACK: &str = "layers";
    pub const SEARCH: &str = "search";
    pub const CLOSE: &str = "x";
    pub const CHECK: &str = "check";
    pub const DASH: &str = "minus";
    pub const SORT_UP: &str = "chevron-up";
    pub const SORT_DOWN: &str = "chevron-down";
    pub const DONE: &str = "circle-check";
    pub const IMAGE_MISSING: &str = "image-off";
    pub const DEPENDENCIES: &str = "puzzle";
    pub const DESCRIPTION: &str = "file-text";
    pub const SPARKLES: &str = "sparkles";
    pub const COPY: &str = "copy";
    pub const BACK: &str = "chevron-left";
    pub const FORWARD: &str = "chevron-right";
    pub const SHIELD: &str = "shield";
    pub const SAVE: &str = "save";
}

#[cfg(test)]
pub(crate) const ICONS_IN_USE: &[&str] = &[
    icon::ADD,
    icon::REMOVE,
    icon::DELTA,
    icon::HIDE,
    icon::UNHIDE,
    icon::DISABLED,
    icon::ENABLE,
    icon::UNDO,
    icon::REDO,
    icon::LIST,
    icon::RECENT,
    icon::ROLLBACK,
    icon::PLAY,
    icon::REFRESH,
    icon::SETTINGS,
    icon::DELETE,
    icon::EXTERNAL,
    icon::WARNING,
    icon::SIZE,
    icon::CALENDAR,
    icon::SUBSCRIBERS,
    icon::AUTHOR,
    icon::VERSIONS,
    icon::ID,
    icon::WORKSHOP,
    icon::LOCAL,
    icon::DLC,
    icon::PACK,
    icon::SEARCH,
    icon::CLOSE,
    icon::CHECK,
    icon::DASH,
    icon::SORT_UP,
    icon::SORT_DOWN,
    icon::DONE,
    icon::IMAGE_MISSING,
    icon::DEPENDENCIES,
    icon::DESCRIPTION,
    icon::SPARKLES,
    icon::COPY,
    icon::BACK,
    icon::FORWARD,
    icon::SHIELD,
    icon::SAVE,
];

/// Starts from GPUI Kit's bundled dark theme (neutral, white primary) and
/// tunes it to the metallic palette so kit components (inputs, tooltips,
/// scrollbars) match the custom views.
pub fn apply_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let p = palette();
    let theme = Theme::global_mut(cx);
    theme.radius = px(6.);
    theme.radius_lg = px(10.);

    let c = &mut theme.colors;
    c.background = p.canvas;
    c.foreground = p.text;
    c.border = p.border;
    c.input = p.border;
    c.ring = p.border_strong;
    c.muted = p.surface_raised;
    c.muted_foreground = p.text_muted;
    c.popover = p.surface_raised;
    c.popover_foreground = p.text;
    c.secondary = p.surface_raised;
    c.secondary_hover = p.surface_hover;
    c.secondary_active = p.border;
    c.secondary_foreground = p.text;
    c.accent = p.surface_hover;
    c.accent_foreground = p.text;

    c.primary = p.silver;
    c.primary_hover = p.silver_hover;
    c.primary_active = p.silver;
    c.primary_foreground = p.on_silver;
    c.button_primary = p.silver;
    c.button_primary_hover = p.silver_hover;
    c.button_primary_active = p.silver;
    c.button_primary_foreground = p.on_silver;

    c.list = p.canvas;
    c.list_even = p.canvas;
    c.list_hover = p.wash_hover;
    c.list_active = p.wash_selected;
    c.list_active_border = p.border_strong;
    c.list_head = p.surface;

    c.warning = p.warning;
    c.danger = p.danger;
    c.scrollbar = hsla(0.0, 0.0, 0.0, 0.0);
    c.scrollbar_thumb = hsla(0.0, 0.0, 1.0, 0.14);
    c.scrollbar_thumb_hover = hsla(0.0, 0.0, 1.0, 0.26);
}
