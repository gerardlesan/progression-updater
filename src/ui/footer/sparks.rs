use gpui_kit::*;
use std::f32::consts::TAU;

/// A small burst of silver and white sparks around the Apply button's
/// "Done!" state. `t` runs from 0 (just finished) to 1 (gone).
pub fn render_sparks(t: f32) -> impl IntoElement {
    let t = t.clamp(0.0, 1.0);
    let travel_ease = 1.0 - (1.0 - t).powi(3);
    let alpha = if t < 0.12 {
        t / 0.12
    } else {
        (1.0 - (t - 0.12) / 0.88).powf(1.5)
    }
    .clamp(0.0, 1.0);

    // Silver, white and a cool steel, so the burst reads as metal, not confetti.
    let colors = [
        hsla(0.0, 0.0, 1.0, alpha),
        hsla(215.0 / 360.0, 0.14, 0.78, alpha),
        hsla(210.0 / 360.0, 0.22, 0.88, alpha),
    ];

    const COUNT: usize = 16;
    let mut layer = div().absolute().inset_0();
    for i in 0..COUNT {
        let angle = (i as f32 / COUNT as f32) * TAU + if i % 2 == 0 { 0.17 } else { -0.09 };
        let radius_x = 62.0 + (i % 3) as f32 * 9.0;
        let radius_y = 19.0 + (i % 2) as f32 * 5.0;
        let travel = 12.0 + (i % 4) as f32 * 7.0;
        let dx = angle.cos() * (radius_x + travel * travel_ease);
        let dy = angle.sin() * (radius_y + travel * travel_ease) - 5.0 * travel_ease;
        let base = if i % 3 == 0 { 4.5 } else { 3.0 } * (1.0 - 0.4 * t);
        // Alternate short rays and dots.
        let (w, h) = if i % 2 == 0 {
            ((base * 2.0).max(2.0), (base * 0.7).max(1.5))
        } else {
            (base, base)
        };
        layer = layer.child(
            div()
                .absolute()
                .left(relative(0.5))
                .top(relative(0.5))
                .ml(px(dx - w * 0.5))
                .mt(px(dy - h * 0.5))
                .w(px(w))
                .h(px(h))
                .rounded_full()
                .bg(colors[i % colors.len()]),
        );
    }
    layer
}
