use crate::ui::theme::{Round, Shape, flat, icon, metal_fill, palette};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Off,
    On,
    Mixed,
}

/// The visual part of a checkbox. Hit testing lives on the surrounding cell so
/// the whole column is a drag-paint target. `pop` plays a GPU-composited scale
/// and opacity pop on the glyph without triggering layout reflow.
pub fn check_box(state: CheckState, pop: Option<u64>) -> AnyElement {
    let p = palette();
    let mark = match state {
        CheckState::Off => None,
        CheckState::On => Some(icon::CHECK),
        CheckState::Mixed => Some(icon::DASH),
    };
    let boxed = div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .round(Round::CHECK)
        .border_1()
        .map(|el| match state {
            CheckState::Off => el.border_color(p.border_strong).bg(p.surface),
            _ => el.border_color(p.silver).bg(metal_fill()),
        })
        .when_some(mark, |el, name| {
            let glyph = flat(name, px(12.), p.on_silver);
            match pop {
                Some(generation) => el.child(glyph.with_animation(
                    ("check-glyph-pop", generation as usize),
                    Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                    |svg, t| {
                        let s = 0.65 + 0.35 * t;
                        svg.with_transformation(Transformation::scale(size(s, s)))
                    },
                )),
                None => el.child(glyph),
            }
        });

    let holder = div()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .child(boxed);

    match pop {
        Some(generation) => holder
            .with_animation(
                ("check-pop", generation as usize),
                Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                |el, t| el.opacity(0.55 + 0.45 * t),
            )
            .into_any_element(),
        None => holder.into_any_element(),
    }
}
