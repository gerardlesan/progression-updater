//! Shared removal-safety card & evidence list rendering used by both the
//! preview pane and grid row hover tooltips.

use crate::safety::{EvidenceItem, EvidenceTone, SafetyReport};
use crate::ui::grid::render_safety_indicator;
use crate::ui::theme::{Round, Shape, icon, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::section_title;

pub(crate) fn safety_scope_label(report: &SafetyReport) -> String {
    match &report.checked_save {
        Some(name) => format!("Checked against {name}"),
        None => "Static analysis only".to_string(),
    }
}

pub(crate) fn evidence_tone_colors(tone: EvidenceTone) -> (Hsla, Hsla) {
    let p = palette();
    match tone {
        EvidenceTone::Good => (p.safety_safe, p.text_muted),
        EvidenceTone::Note => (p.text_subtle, p.text_muted),
        EvidenceTone::Warn => (p.safety_risky, p.text),
        EvidenceTone::Danger => (p.safety_unsafe, p.text),
    }
}

pub(crate) fn render_safety_evidence_list(
    evidence: &[EvidenceItem],
    line_height_ratio: f32,
) -> impl IntoElement {
    v_flex().gap_1().children(evidence.iter().map(move |item| {
        let (dot_color, text_color) = evidence_tone_colors(item.tone);
        h_flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .mt(px(5.))
                    .size(px(4.))
                    .flex_none()
                    .rounded_full()
                    .bg(dot_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .line_height(relative(line_height_ratio))
                    .text_color(text_color)
                    .child(item.text.clone()),
            )
    }))
}

pub(super) fn render_safety_card(report: Option<&SafetyReport>) -> Option<impl IntoElement> {
    let report = report?;
    let p = palette();
    Some(
        v_flex()
            .gap_2()
            .p_3()
            .round(Round::BUTTON)
            .border_1()
            .border_color(p.border)
            .bg(p.surface_raised)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(section_title(icon::SHIELD, "Removal safety"))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(p.text_subtle)
                                    .child(safety_scope_label(report)),
                            ),
                    )
                    .child(render_safety_indicator(report.tier)),
            )
            .child(
                div()
                    .text_xs()
                    .line_height(relative(1.4))
                    .text_color(p.text)
                    .child(report.why.clone()),
            )
            .child(render_safety_evidence_list(&report.evidence, 1.4)),
    )
}
