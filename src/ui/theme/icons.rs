//! The icon set: official Lucide icons (the copies GPUI Kit bundles, Lucide
//! 1.43.0). `svg()` paints one flat color, so the chrome variant is produced
//! as a real file: [`MetalAssets`] serves `metal/<px>/<name>.svg` by
//! rewriting the Lucide source, and [`metal`] draws it with `img()`, which
//! keeps the gradient. Each file is generated at the exact size it is shown
//! at, so GPUI rasterizes it at 2× and scales by exactly half: strokes stay
//! even instead of being smeared by a large downscale. [`flat`] is the plain
//! `svg()` variant for colored icons, icons on silver, and icons that rotate.

use gpui_kit::{
    AssetSource, Hsla, Img, IntoElement, Pixels, Result, SharedString, Styled, Svg, img, svg,
};
use std::borrow::Cow;

const APP_LOGO_PATH: &str = "app/logo.png";
/// The Progression Modpack emblem, cut out by `assets/make_icon.py`.
const APP_LOGO_PNG: &[u8] = include_bytes!("../../../assets/icons/progressionupdticon-64.png");

/// Chrome gradient in the 24×24 Lucide space: white over the top third, then a
/// soft fade to cool silver. Picked from a sheet of variants: a darker
/// "horizon band" looked more like chrome but split icons mid-height, so
/// parallel lines (like the list icon's) came out unequal.
/// User-space units, because a perfectly horizontal stroke has a zero-height
/// bounding box and would not paint with the default units.
const CHROME_DEFS: &str = r##"<defs><linearGradient id="chrome" gradientUnits="userSpaceOnUse" x1="12" y1="2" x2="12" y2="22"><stop offset="0" stop-color="#ffffff"/><stop offset="0.3" stop-color="#f6f7f9"/><stop offset="1" stop-color="#b4bbc5"/></linearGradient></defs>"##;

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

fn px_u32(size: Pixels) -> u32 {
    f32::from(size).round().max(1.0) as u32
}

/// A chrome-gradient Lucide icon.
pub fn metal(name: &'static str, size: Pixels) -> Img {
    img(SharedString::from(format!("metal/{}/{name}.svg", px_u32(size))))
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
    use super::metalize_svg;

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
