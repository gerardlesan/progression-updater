use gpui_kit::*;
use std::f32::consts::TAU;

/// Renders a crisp celebratory burst of small corporate sparks around the Apply "Done!" button.
/// `progress` runs from 0.0 (just completed) to 1.0 (faded out).
pub fn render_corporate_sparks(progress: f32) -> impl IntoElement {
    let t = progress.clamp(0.0, 1.0);
    // Ease-out cubic travel, quick fade-in then smooth fade-out
    let ease = 1.0 - (1.0 - t).powi(3);
    let alpha = if t < 0.15 {
        t / 0.15
    } else {
        (1.0 - ((t - 0.15) / 0.85)).powf(1.4)
    }
    .clamp(0.0, 1.0);

    // 14 deterministic geometric sparks radiating outward around the button perimeter
    const SPARK_COUNT: usize = 14;
    let colors: [Hsla; 4] = [
        hsla(296.0 / 360.0, 0.95, 0.76, alpha), // bright orchid pink
        hsla(282.0 / 360.0, 0.90, 0.68, alpha), // vivid purple
        hsla(328.0 / 360.0, 0.92, 0.74, alpha), // rose pink
        hsla(142.0 / 360.0, 0.78, 0.68, alpha), // crisp celebratory mint
    ];

    let mut layer = div().absolute().inset_0();

    for i in 0..SPARK_COUNT {
        let frac = i as f32 / SPARK_COUNT as f32;
        let angle = frac * TAU + if i % 2 == 0 { 0.18 } else { -0.11 };
        // Elliptical burst around a wide button
        let base_rx = 58.0 + (i % 3) as f32 * 8.0;
        let base_ry = 18.0 + (i % 2) as f32 * 5.0;
        let travel = 14.0 + (i % 4) as f32 * 7.0;

        let dx = angle.cos() * (base_rx + travel * ease);
        let dy = angle.sin() * (base_ry + travel * ease) - 6.0 * ease;

        let color = colors[i % colors.len()];
        let is_dash = i % 2 == 0;
        let dot_size = if i % 3 == 0 { 5.0 } else { 3.5 } * (1.0 - 0.35 * t);

        let spark = if is_dash {
            // Small crisp corporate pill/ray spark
            let w = (dot_size * 1.9).max(2.0);
            let h = (dot_size * 0.75).max(2.0);
            div()
                .absolute()
                .left(relative(0.5))
                .top(relative(0.5))
                .ml(px(dx - w * 0.5))
                .mt(px(dy - h * 0.5))
                .w(px(w))
                .h(px(h))
                .rounded_full()
                .bg(color)
        } else {
            // Small bright diamond/circle spark
            div()
                .absolute()
                .left(relative(0.5))
                .top(relative(0.5))
                .ml(px(dx - dot_size * 0.5))
                .mt(px(dy - dot_size * 0.5))
                .w(px(dot_size))
                .h(px(dot_size))
                .rounded_full()
                .bg(color)
        };

        layer = layer.child(spark);
    }

    layer
}
