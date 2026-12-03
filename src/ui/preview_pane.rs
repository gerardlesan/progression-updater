use crate::diff::ModPreviewData;
use crate::process_guard::open_external_url;
use crate::state_store::ChangeKind;
use crate::ui::bbcode::{BbBlock, parse_bbcode};
use crate::ui::theme::palette;
use chrono::{DateTime, Utc};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

#[derive(Clone, Copy)]
pub struct PreviewPaneOptions {
    pub pinned: bool,
    pub is_loading_meta: bool,
}

/// Renders the 25-30% width live Mod Preview sidebar (shared between main view and Entire List modal).
pub fn render_preview_pane(
    id_prefix: &'static str,
    preview: Option<&ModPreviewData>,
    opts: PreviewPaneOptions,
    on_unpin: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>>,
    extra_action: Option<(SharedString, Hsla, Box<dyn Fn(&mut Window, &mut App) + 'static>)>,
) -> impl IntoElement {
    let p = palette();

    let Some(data) = preview else {
        return v_flex()
            .id((id_prefix, 0usize))
            .size_full()
            .bg(p.surface)
            .border_l_1()
            .border_color(p.border_subtle)
            .items_center()
            .justify_center()
            .p_5()
            .gap_2()
            .child(
                div()
                    .w(px(40.))
                    .h(px(40.))
                    .rounded_lg()
                    .bg(p.accent_soft)
                    .border_1()
                    .border_color(p.accent_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(p.accent_hover)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("✦"),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child("Hover a mod to preview"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .text_center()
                    .child("Pass over any row to inspect its thumbnail, description, size, and dependencies. Click a row to pin it."),
            )
            .into_any_element();
    };

    let (status_color, status_bg, status_border) = match data.change_kind {
        Some(ChangeKind::Add) => (p.add, p.add_bg, p.add_border),
        Some(ChangeKind::Remove) => (p.remove, p.remove_bg, p.remove_border),
        None => (p.accent_hover, p.accent_soft, p.accent_border),
    };

    // Thumbnail / banner
    let banner = if let Some(img_path) = &data.preview_image_path {
        div()
            .w_full()
            .h(px(148.))
            .rounded_md()
            .overflow_hidden()
            .bg(p.canvas)
            .border_1()
            .border_color(p.border_subtle)
            .child(
                img(img_path.clone())
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element()
    } else {
        div()
            .w_full()
            .h(px(104.))
            .rounded_md()
            .bg(p.surface_elevated)
            .border_1()
            .border_color(p.border_subtle)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child(if opts.is_loading_meta {
                        "Loading Workshop preview…"
                    } else {
                        "No preview image cached"
                    }),
            )
            .into_any_element()
    };

    // Compact metadata chips
    let mut meta_items: Vec<(&'static str, String)> = Vec::new();
    if let Some(sz) = data.file_size {
        meta_items.push(("Size", format_bytes(sz)));
    }
    if let Some(ts) = data.time_updated
        && let Some(dt) = DateTime::<Utc>::from_timestamp(ts, 0)
    {
        meta_items.push(("Updated", dt.format("%Y-%m-%d").to_string()));
    }
    if let Some(subs) = data.subscriptions {
        meta_items.push(("Subs", format_compact_count(subs)));
    }
    if !data.supported_versions.is_empty() {
        meta_items.push(("RimWorld", data.supported_versions.join(", ")));
    }

    let bb_blocks = parse_bbcode(&data.description);
    let workshop_link = data.workshop_url.clone();

    let mut content = v_flex()
        .id((id_prefix, 1usize))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .child(banner);

    // Header: Title + Pin indicator
    let mut header = v_flex().gap_1();
    if opts.pinned {
        let mut pin_row = h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(p.accent_soft)
                    .border_1()
                    .border_color(p.accent_border)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_hover)
                    .child("Pinned Preview"),
            );
        if let Some(unpin_cb) = on_unpin {
            pin_row = pin_row.child(
                div()
                    .id((id_prefix, 901usize))
                    .cursor_pointer()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .text_color(p.text_muted)
                    .hover(|s| s.bg(p.surface_hover).text_color(p.text))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        unpin_cb(window, cx);
                    })
                    .child("Unpin"),
            );
        }
        header = header.child(pin_row);
    }

    header = header.child(
        div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(data.title.clone()),
    );

    // Badges row
    let mut badge_row = h_flex().flex_wrap().gap_1p5().items_center().child(
        div()
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .bg(status_bg)
            .border_1()
            .border_color(status_border)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(status_color)
            .child(data.status_label.clone()),
    );
    badge_row = badge_row.child(
        div()
            .px_1p5()
            .py_0p5()
            .rounded_sm()
            .bg(p.surface_elevated)
            .border_1()
            .border_color(p.border_subtle)
            .text_xs()
            .text_color(p.text_muted)
            .child(data.source_label.clone()),
    );
    if let Some(author) = &data.author {
        badge_row = badge_row.child(
            div()
                .text_xs()
                .text_color(p.text_subtle)
                .child(format!("by {author}")),
        );
    }
    header = header.child(badge_row);

    // IDs subtitle
    let mut id_parts = Vec::new();
    if let Some(wid) = data.workshop_id {
        id_parts.push(format!("ID {wid}"));
    }
    if let Some(pkg) = &data.package_id {
        id_parts.push(pkg.clone());
    }
    if !id_parts.is_empty() {
        header = header.child(
            div()
                .text_xs()
                .text_color(p.text_subtle)
                .child(id_parts.join(" · ")),
        );
    }
    content = content.child(header);

    // Warnings callout
    if !data.warnings.is_empty() {
        let mut warn_box = v_flex()
            .p_2()
            .rounded_md()
            .bg(p.warning_bg)
            .border_1()
            .border_color(p.warning_border)
            .gap_1();
        for w in &data.warnings {
            warn_box = warn_box.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.warning)
                    .child(format!("⚠ {w}")),
            );
        }
        content = content.child(warn_box);
    }

    // Metadata grid
    if !meta_items.is_empty() {
        let mut meta_grid = h_flex().flex_wrap().gap_1p5();
        for (k, v) in meta_items {
            meta_grid = meta_grid.child(
                v_flex()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(div().text_xs().text_color(p.text_subtle).child(k))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(v),
                    ),
            );
        }
        content = content.child(meta_grid);
    }

    // Dependencies
    if !data.dependencies.is_empty() {
        let mut dep_box = v_flex().gap_1().child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_muted)
                .child("Dependencies"),
        );
        let mut chips = h_flex().flex_wrap().gap_1();
        for dep in &data.dependencies {
            let label = dep
                .display_name
                .clone()
                .unwrap_or_else(|| dep.package_id.clone());
            chips = chips.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border_subtle)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(label),
            );
        }
        dep_box = dep_box.child(chips);
        content = content.child(dep_box);
    }

    // Tags
    if !data.tags.is_empty() {
        let mut tag_row = h_flex().flex_wrap().gap_1();
        for tag in data.tags.iter().take(6) {
            tag_row = tag_row.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_full()
                    .bg(p.accent_soft)
                    .text_xs()
                    .text_color(p.accent_hover)
                    .child(tag.clone()),
            );
        }
        content = content.child(tag_row);
    }

    // Description
    let mut desc_col = v_flex().gap_1p5().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text_muted)
            .child("Description"),
    );

    if bb_blocks.is_empty() {
        desc_col = desc_col.child(
            div()
                .text_xs()
                .text_color(p.text_subtle)
                .child(if opts.is_loading_meta {
                    "Fetching description from Steam Workshop…"
                } else {
                    "No description available."
                }),
        );
    } else {
        for block in bb_blocks.into_iter().take(60) {
            match block {
                BbBlock::Heading(h) => {
                    desc_col = desc_col.child(
                        div()
                            .pt_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_hover)
                            .child(h),
                    );
                }
                BbBlock::Paragraph(text) => {
                    desc_col = desc_col.child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .line_height(relative(1.45))
                            .child(text),
                    );
                }
                BbBlock::Bullet(text) => {
                    desc_col = desc_col.child(
                        h_flex()
                            .items_start()
                            .gap_1p5()
                            .child(div().text_xs().text_color(p.accent).child("•"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .line_height(relative(1.4))
                                    .child(text),
                            ),
                    );
                }
                BbBlock::Quote(text) => {
                    desc_col = desc_col.child(
                        div()
                            .pl_2()
                            .border_l_2()
                            .border_color(p.accent_border)
                            .text_xs()
                            .text_color(p.text_subtle)
                            .child(text),
                    );
                }
                BbBlock::Divider => {
                    desc_col = desc_col.child(div().h(px(1.)).w_full().bg(p.border_subtle).my_1());
                }
            }
        }
    }
    content = content.child(desc_col);

    // Sticky footer actions inside preview sidebar
    let mut footer = h_flex()
        .p_2p5()
        .gap_2()
        .border_t_1()
        .border_color(p.border_subtle)
        .bg(p.surface);

    if let Some(url) = workshop_link {
        footer = footer.child(
            div()
                .id((id_prefix, 902usize))
                .flex_1()
                .cursor_pointer()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(p.surface_elevated)
                .border_1()
                .border_color(p.border)
                .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .text_center()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = open_external_url(&url);
                })
                .child("Open Workshop ↗"),
        );
    }

    if let Some((label, color, cb)) = extra_action {
        footer = footer.child(
            div()
                .id((id_prefix, 903usize))
                .cursor_pointer()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(p.surface_elevated)
                .border_1()
                .border_color(p.border)
                .hover(|s| s.bg(p.surface_hover))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    cb(window, cx);
                })
                .child(label),
        );
    }

    v_flex()
        .size_full()
        .bg(p.surface)
        .border_l_1()
        .border_color(p.border_subtle)
        .child(content)
        .child(footer)
        .into_any_element()
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
