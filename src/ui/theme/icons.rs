//! The icon set: official Lucide icons (the copies GPUI Kit bundles, Lucide
//! 1.43.0), drawn two ways that `svg()` cannot do:
//!
//! - `metal/<px>/<name>.svg`: white with a chrome gradient.
//! - `glow/<rrggbb>/<px>/<name>.svg`: one bright color with a soft glow of the same color.
//!
//! [`MetalAssets`] produces these files on request by rewriting the Lucide
//! source, and [`metal`] / [`glow`] draw them with `img()`, which keeps
//! gradients and filters. Each file is generated at the exact size it is shown
//! at, so GPUI rasterizes it at 2× and scales by exactly half: strokes stay
//! even instead of being smeared by a large downscale. [`flat`] is the plain
//! `svg()` variant for icons on silver or icons that rotate.

use gpui_kit::{
    AssetSource, Hsla, Img, IntoElement, Pixels, Result, SharedString, Styled, Svg, img, svg,
};
use std::borrow::Cow;

const APP_LOGO_PATH: &str = "app/logo.png";
/// The Progression Modpack emblem, cut out by `assets/make_icon.py`.
const APP_LOGO_PNG: &[u8] = include_bytes!("../../../assets/icons/progressionupdticon-64.png");

/// Chrome gradient in the 24×24 Lucide space: bright top, a darker horizon band, a lighter base.
/// User-space units, because a perfectly horizontal stroke has a zero-height
/// bounding box and would not paint with the default units.
const CHROME_DEFS: &str = r##"<defs><linearGradient id="chrome" gradientUnits="userSpaceOnUse" x1="12" y1="2" x2="12" y2="22"><stop offset="0" stop-color="#ffffff"/><stop offset="0.48" stop-color="#e6e9ee"/><stop offset="0.52" stop-color="#b3bac4"/><stop offset="1" stop-color="#eef1f4"/></linearGradient></defs>"##;

/// Application assets: the logo, the generated icon variants, and GPUI Kit's Lucide catalog.
pub struct MetalAssets;

impl AssetSource for MetalAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_LOGO_PATH {
            return Ok(Some(Cow::Borrowed(APP_LOGO_PNG)));
        }
        if let Some(rest) = path.strip_prefix("metal/") {
            let (size, name) = split_size(rest)?;
            return lucide(name).map(|src| src.map(|s| owned(metalize_svg(&s, size))));
        }
        if let Some(rest) = path.strip_prefix("glow/") {
            let (color, rest) = rest
                .split_once('/')
                .ok_or_else(|| anyhow::anyhow!("bad glow path {path}"))?;
            let (size, name) = split_size(rest)?;
            return lucide(name).map(|src| src.map(|s| owned(glow_svg(&s, color, size))));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

fn owned(s: String) -> Cow<'static, [u8]> {
    Cow::Owned(s.into_bytes())
}

fn split_size(rest: &str) -> Result<(u32, &str)> {
    let (size, name) = rest
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("icon path without a size: {rest}"))?;
    Ok((size.parse()?, name))
}

fn lucide(file: &str) -> Result<Option<String>> {
    Ok(gpui_kit::assets::AllAssets
        .load(&format!("icons/{file}"))?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// Sets the intrinsic size and puts `defs` right after the opening `<svg …>` tag.
fn resize_and_inject(source: &str, size: u32, defs: &str) -> String {
    let resized = source
        .replace("width=\"24\"", &format!("width=\"{size}\""))
        .replace("height=\"24\"", &format!("height=\"{size}\""));
    match resized
        .find("<svg")
        .and_then(|start| resized[start..].find('>').map(|o| start + o + 1))
    {
        Some(at) => format!("{}{defs}{}", &resized[..at], &resized[at..]),
        None => resized,
    }
}

/// Rewrites a Lucide SVG so every stroke and fill uses the chrome gradient.
pub fn metalize_svg(source: &str, size: u32) -> String {
    let recolored = source
        .replace("stroke=\"currentColor\"", "stroke=\"url(#chrome)\"")
        .replace("fill=\"currentColor\"", "fill=\"url(#chrome)\"");
    resize_and_inject(&recolored, size, CHROME_DEFS)
}

/// Rewrites a Lucide SVG in one color (`rrggbb`) with a soft glow of that color behind it.
/// The filter region is in user space for the same zero-height reason as the gradient.
pub fn glow_svg(source: &str, color: &str, size: u32) -> String {
    let color = format!("#{color}");
    let recolored = source
        .replace("stroke=\"currentColor\"", &format!("stroke=\"{color}\""))
        .replace("fill=\"currentColor\"", &format!("fill=\"{color}\""));
    let defs = r#"<defs><filter id="glow" filterUnits="userSpaceOnUse" x="0" y="0" width="24" height="24"><feGaussianBlur in="SourceGraphic" stdDeviation="1.6" result="blur"/><feComponentTransfer in="blur" result="soft"><feFuncA type="linear" slope="0.85"/></feComponentTransfer><feMerge><feMergeNode in="soft"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs><g filter="url(#glow)">"#;
    let with_group = resize_and_inject(&recolored, size, defs);
    match with_group.rfind("</svg>") {
        Some(end) => format!("{}</g>{}", &with_group[..end], &with_group[end..]),
        None => with_group,
    }
}

fn px_u32(size: Pixels) -> u32 {
    f32::from(size).round().max(1.0) as u32
}

/// A chrome-gradient Lucide icon.
pub fn metal(name: &'static str, size: Pixels) -> Img {
    img(SharedString::from(format!("metal/{}/{name}.svg", px_u32(size))))
        .size(size)
        .flex_none()
}

/// A Lucide icon in one bright color with a matching soft glow.
pub fn glow(name: &'static str, rgb_hex: &'static str, size: Pixels) -> Img {
    img(SharedString::from(format!(
        "glow/{rgb_hex}/{}/{name}.svg",
        px_u32(size)
    )))
    .size(size)
    .flex_none()
}

/// A flat single-color Lucide icon (for icons on silver, or icons that rotate).
pub fn flat(name: &'static str, size: Pixels, color: Hsla) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(size)
        .flex_none()
        .text_color(color)
}

/// The application logo: the Progression Modpack emblem.
pub fn logo(size: Pixels) -> impl IntoElement {
    img(APP_LOGO_PATH).size(size).flex_none()
}

#[cfg(test)]
mod tests {
    use super::{glow_svg, metalize_svg};

    const SRC: &str = r#"<svg
  xmlns="http://www.w3.org/2000/svg"
  width="24"
  height="24"
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
>
  <path d="M5 12h14" />
</svg>"#;

    #[test]
    fn metalize_injects_gradient_inside_svg_and_sets_size() {
        let out = metalize_svg(SRC, 16);
        assert!(out.contains("stroke=\"url(#chrome)\""));
        assert!(!out.contains("currentColor"));
        assert!(out.contains("width=\"16\"") && out.contains("viewBox=\"0 0 24 24\""));
        let defs_at = out.find("<defs>").expect("defs injected");
        assert!(out.find('>').unwrap() < defs_at && defs_at < out.find("<path").unwrap());
    }

    #[test]
    fn glow_wraps_paths_in_a_filtered_group() {
        let out = glow_svg(SRC, "4ade80", 16);
        assert!(out.contains("stroke=\"#4ade80\""));
        let group = out.find("<g filter=").unwrap();
        assert!(group < out.find("<path").unwrap());
        assert!(out.trim_end().ends_with("</g></svg>"));
    }

    #[test]
    fn every_icon_the_ui_uses_exists() {
        use gpui_kit::AssetSource;
        for name in super::super::ICONS_IN_USE {
            let path = format!("icons/{name}.svg");
            assert!(
                gpui_kit::assets::AllAssets.load(&path).ok().flatten().is_some(),
                "missing icon {path}"
            );
        }
    }
}
