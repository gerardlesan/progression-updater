use gpui_kit::{Background, Hsla, hsla, linear_color_stop, linear_gradient, rgb};

/// Metallic dark palette: graphite surfaces, white text, silver accents.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub canvas: Hsla,
    pub surface: Hsla,
    pub surface_raised: Hsla,
    pub surface_hover: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub border_strong: Hsla,

    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_subtle: Hsla,

    /// Silver used for the single primary action and checked controls.
    pub silver: Hsla,
    pub silver_hover: Hsla,
    pub on_silver: Hsla,

    /// Translucent white washes for row hover, selection, pin and drop targets.
    pub wash_hover: Hsla,
    pub wash_selected: Hsla,
    pub wash_pinned: Hsla,
    pub wash_drop: Hsla,
    pub overlay: Hsla,

    /// Addition and removal markers (green-400 and red-400).
    pub add: Hsla,
    pub remove: Hsla,

    pub warning: Hsla,
    pub warning_wash: Hsla,
    pub danger: Hsla,

    /// Removal safety 4-tier ramp: green -> yellowish green -> light orange -> metallic red.
    pub safety_safe: Hsla,
    pub safety_likely: Hsla,
    pub safety_risky: Hsla,
    pub safety_unsafe: Hsla,
    pub safety_dot_off: Hsla,
}

pub fn palette() -> Palette {
    Palette {
        canvas: rgb(0x0a0b0d).into(),
        surface: rgb(0x101215).into(),
        surface_raised: rgb(0x16181c).into(),
        surface_hover: rgb(0x1c1f24).into(),
        border: rgb(0x262a30).into(),
        border_subtle: rgb(0x1a1d21).into(),
        border_strong: rgb(0x3a3f47).into(),

        text: rgb(0xedeff2).into(),
        text_muted: rgb(0x979ca6).into(),
        text_subtle: rgb(0x60656e).into(),

        silver: rgb(0xdfe3e8).into(),
        silver_hover: rgb(0xf4f6f8).into(),
        on_silver: rgb(0x0c0d10).into(),

        wash_hover: hsla(0.0, 0.0, 1.0, 0.035),
        wash_selected: hsla(0.0, 0.0, 1.0, 0.06),
        wash_pinned: hsla(0.0, 0.0, 1.0, 0.09),
        wash_drop: hsla(0.0, 0.0, 1.0, 0.14),
        overlay: hsla(0.0, 0.0, 0.0, 0.62),

        add: rgb(0x4ade80).into(),
        remove: rgb(0xf87171).into(),

        warning: rgb(0xe2b866).into(),
        warning_wash: hsla(40.0 / 360.0, 0.68, 0.64, 0.10),
        danger: rgb(0xe5737c).into(),

        safety_safe: rgb(0x4ade80).into(),
        safety_likely: rgb(0xa3e635).into(),
        safety_risky: rgb(0xfb923c).into(),
        safety_unsafe: rgb(0xe3525f).into(),
        safety_dot_off: hsla(0.0, 0.0, 1.0, 0.14),
    }
}

/// Brushed metallic-red gradient fill for Unsafe tier dots.
pub fn metallic_red_fill() -> Background {
    linear_gradient(
        180.,
        linear_color_stop(rgb(0xff8a95), 0.0),
        linear_color_stop(rgb(0xb02232), 1.0),
    )
}

/// Brushed-silver fill for the primary action and checked controls.
pub fn metal_fill() -> Background {
    linear_gradient(
        180.,
        linear_color_stop(rgb(0xf6f7f9), 0.0),
        linear_color_stop(rgb(0xb7bec8), 1.0),
    )
}

/// Same fill, one step brighter, for hover.
pub fn metal_fill_hover() -> Background {
    linear_gradient(
        180.,
        linear_color_stop(rgb(0xffffff), 0.0),
        linear_color_stop(rgb(0xcdd3db), 1.0),
    )
}

/// Dark graphite fill for raised chrome (active tab, header).
pub fn graphite_fill() -> Background {
    linear_gradient(
        180.,
        linear_color_stop(rgb(0x2c3037), 0.0),
        linear_color_stop(rgb(0x1b1e23), 1.0),
    )
}

/// Barely-there sheen for the header and footer bars.
pub fn chrome_fill() -> Background {
    linear_gradient(
        180.,
        linear_color_stop(rgb(0x14161a), 0.0),
        linear_color_stop(rgb(0x0f1114), 1.0),
    )
}

/// Translucent silver for the progress fill, so white text stays readable over it.
pub fn progress_fill() -> Background {
    linear_gradient(
        90.,
        linear_color_stop(hsla(0.0, 0.0, 1.0, 0.10), 0.0),
        linear_color_stop(hsla(0.0, 0.0, 1.0, 0.30), 1.0),
    )
}
