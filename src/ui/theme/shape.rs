//! Rounded corners: the one place radii come from.
//!
//! GPUI clips children to a plain rectangle. `overflow_hidden()` ignores the
//! container's `rounded(..)`: its `ContentMask` has bounds but no corner
//! radii. A child that paints against a rounded container's edge (a header
//! band, a hover or selection wash, a progress fill, an image, a sweeping
//! sheen) therefore keeps its square corner, which pokes past the border's
//! curve as a sliver of rectangle.
//!
//! Clipping cannot fix that; geometry can. Every layer painted against a
//! rounded edge carries the concentric inner radius (the outer radius minus
//! the 1 px border) on each corner it touches, and content that moves under a
//! corner (a scrolled list) stays [`Round::clearance`] away from it. The
//! carousel tiles, painted by hand, follow the same rule through
//! [`Round::inset`] and [`Round::inner`].
//!
//! So a rounded container takes [`Shape::round`], a child flush with its
//! edges takes [`Shape::flush`], a moving highlight takes [`sweep_band`], and
//! a test keeps raw radii (`rounded(px(..))`) out of the rest of the UI.

use gpui_kit::{Bounds, Corners, Div, Pixels, Styled, div, point, px, relative, size};

/// Border width of every rounded frame in the app.
pub const BORDER: f32 = 1.0;

/// The outer corner radius of a rounded frame with a [`BORDER`] px border.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Round(f32);

impl Round {
    /// Checkboxes.
    pub const CHECK: Self = Self(4.);
    /// Menu items, dropdowns, small inline controls.
    pub const ITEM: Self = Self(6.);
    /// Icon buttons and compact buttons.
    pub const CONTROL: Self = Self(7.);
    /// Buttons, inline cards and lists.
    pub const BUTTON: Self = Self(8.);
    /// Cards, menus and the preview banner.
    pub const CARD: Self = Self(10.);
    /// Popups and carousel tiles.
    pub const PANEL: Self = Self(12.);
    /// Pills: GPUI clamps a radius to half the shorter side, so this is always
    /// a semicircle.
    pub const PILL: Self = Self(9999.);

    /// Radius of the outer edge, for the container itself.
    pub fn outer(self) -> Pixels {
        px(self.0)
    }

    /// Concentric radius one border-width in: for whatever fills the
    /// container's inside, flush with its edges.
    pub fn inner(self) -> Pixels {
        px((self.0 - BORDER).max(0.))
    }

    /// Corner radii for a layer flush with `sides` of the container's inside:
    /// a corner is rounded where both of its sides touch, square elsewhere.
    pub fn flush(self, sides: Sides) -> Corners<Pixels> {
        let r = self.inner();
        let at = |a: bool, b: bool| if a && b { r } else { px(0.) };
        Corners {
            top_left: at(sides.top, sides.left),
            top_right: at(sides.top, sides.right),
            bottom_right: at(sides.bottom, sides.right),
            bottom_left: at(sides.bottom, sides.left),
        }
    }

    /// How far a square corner must stay from both edges of the inside to
    /// clear the inner curve: `r·(1 − 1/√2)`, rounded up. Use it as padding
    /// around content that cannot be shaped, such as a scrolling list.
    pub fn clearance(self) -> Pixels {
        px((f32::from(self.inner()) * (1.0 - std::f32::consts::FRAC_1_SQRT_2)).ceil())
    }

    /// The inside of a bordered frame, for layers painted by hand.
    pub fn inset(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let b = px(BORDER);
        Bounds::new(
            bounds.origin + point(b, b),
            size(bounds.size.width - b * 2., bounds.size.height - b * 2.),
        )
    }
}

/// Which edges of a rounded container's inside a layer touches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sides {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

impl Sides {
    /// Fills the whole inside (an image, a track).
    pub const ALL: Self = Self {
        top: true,
        right: true,
        bottom: true,
        left: true,
    };
    /// A full-width band along the top (a header, a first row).
    pub const TOP: Self = Self {
        top: true,
        right: true,
        bottom: false,
        left: true,
    };
    /// A full-width band along the bottom (a footer, a last row).
    pub const BOTTOM: Self = Self {
        top: false,
        right: true,
        bottom: true,
        left: true,
    };
    /// A full-height band along the left (the first half of a split button).
    pub const LEFT: Self = Self {
        top: true,
        right: false,
        bottom: true,
        left: true,
    };
    /// A full-height band along the right (the last half of a split button).
    pub const RIGHT: Self = Self {
        top: true,
        right: true,
        bottom: true,
        left: false,
    };

    /// The full-width band of a row in a vertical stack that fills the
    /// inside: the first row touches the top, the last the bottom.
    pub fn row(index: usize, count: usize) -> Self {
        Self {
            top: index == 0,
            right: true,
            bottom: index + 1 == count,
            left: true,
        }
    }
}

/// Rounding for styled elements; the only way the UI sets a corner radius
/// besides `rounded_full()`.
pub trait Shape: Styled + Sized {
    /// Rounds this container's outer corners.
    fn round(self, r: Round) -> Self {
        self.rounded(r.outer())
    }

    /// Shapes a layer flush with `sides` of a container rounded by `r`.
    fn flush(self, r: Round, sides: Sides) -> Self {
        self.corners(r.flush(sides))
    }

    /// Sets each corner's radius, as returned by [`Round::flush`].
    fn corners(self, c: Corners<Pixels>) -> Self {
        self.rounded_tl(c.top_left)
            .rounded_tr(c.top_right)
            .rounded_br(c.bottom_right)
            .rounded_bl(c.bottom_left)
    }
}

impl<T: Styled + Sized> Shape for T {}

/// A highlight band that sweeps across the inside of a container rounded by
/// `r`, `width` being its share of the track (0–1). Give it a background and
/// move it with [`sweep_to`] from an animation. Its height fills the track.
pub fn sweep_band(r: Round, width: f32) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(relative(width.clamp(0.0, 1.0)))
        .flush(r, Sides::ALL)
}

/// Places a [`sweep_band`] of the same `width` at sweep progress `t` (0–1),
/// with `alpha` as extra opacity. The band never leaves the track, because a
/// square band half past a rounded end would poke out of it: it fades in and
/// out at the ends instead of sliding off them.
pub fn sweep_to<E: Styled>(el: E, width: f32, t: f32, alpha: f32) -> E {
    let width = width.clamp(0.0, 1.0);
    let t = t.clamp(0.0, 1.0);
    el.left(relative((1.0 - width) * t))
        .opacity(sweep_envelope(t) * alpha)
}

/// Opacity across a sweep: 0 at both ends, 1 through the middle.
pub fn sweep_envelope(t: f32) -> f32 {
    let edge = 0.18;
    let ramp = |x: f32| {
        let x = (x / edge).clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    ramp(t).min(ramp(1.0 - t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn inner_radius_is_concentric_with_the_border() {
        assert_eq!(Round::BUTTON.inner(), px(7.));
        assert_eq!(Round::PANEL.inner(), px(11.));
        assert_eq!(Round(0.5).inner(), px(0.));
    }

    #[::core::prelude::v1::test]
    fn flush_rounds_only_corners_whose_both_sides_touch() {
        let r = Round::CARD.inner();
        let top = Round::CARD.flush(Sides::TOP);
        assert_eq!((top.top_left, top.top_right), (r, r));
        assert_eq!((top.bottom_left, top.bottom_right), (px(0.), px(0.)));
        let left = Round::CARD.flush(Sides::LEFT);
        assert_eq!((left.top_left, left.bottom_left), (r, r));
        assert_eq!((left.top_right, left.bottom_right), (px(0.), px(0.)));
        assert_eq!(Round::CARD.flush(Sides::default()), Corners::default());
        assert_eq!(Round::CARD.flush(Sides::ALL), Corners::all(r));
    }

    #[::core::prelude::v1::test]
    fn rows_round_the_ends_of_the_stack() {
        assert_eq!(Sides::row(0, 3), Sides::TOP);
        assert_eq!(
            Sides::row(1, 3),
            Sides {
                left: true,
                right: true,
                ..Sides::default()
            }
        );
        assert_eq!(Sides::row(2, 3), Sides::BOTTOM);
        assert_eq!(Sides::row(0, 1), Sides::ALL);
    }

    #[::core::prelude::v1::test]
    fn clearance_puts_a_square_corner_inside_the_curve() {
        for r in [
            Round::CHECK,
            Round::ITEM,
            Round::CONTROL,
            Round::BUTTON,
            Round::CARD,
            Round::PANEL,
        ] {
            let inner = f32::from(r.inner());
            let d = f32::from(r.clearance());
            // The square corner at (d, d) from the inside's corner must lie
            // within the arc centered at (inner, inner).
            let dist = ((inner - d).powi(2) * 2.0).sqrt();
            assert!(
                dist <= inner + 1e-3,
                "{r:?}: corner at {d} sits {dist} from the arc center"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn sweep_fades_at_both_ends() {
        assert_eq!(sweep_envelope(0.0), 0.0);
        assert_eq!(sweep_envelope(1.0), 0.0);
        assert_eq!(sweep_envelope(0.5), 1.0);
    }

    /// GPUI cannot clip to a rounded shape, so a radius set by hand skips the
    /// rule above. Keep every radius in the UI going through `Round`.
    #[::core::prelude::v1::test]
    fn ui_sets_radii_only_through_round() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
        let mut offenders = Vec::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("theme/shape.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let code = line.split("//").next().unwrap_or("");
                    let raw_rounded = code
                        .match_indices(".rounded")
                        .any(|(i, _)| !code[i..].starts_with(".rounded_full()"));
                    let raw_corners = code.contains("Corners::all(px(")
                        || code.contains("corner_radii(px(")
                        || (code.contains("Corners {") && !code.contains("Corners { .."));
                    if raw_rounded || raw_corners {
                        offenders.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "set radii with `Shape::round`/`Shape::flush` and `Round` (theme/shape.rs):\n{}",
            offenders.join("\n")
        );
    }
}
