//! The preview pane: thumbnail, title, properties, dependencies and the
//! Workshop description of the hovered or pinned mod.

mod bbcode;
mod pane;

pub use bbcode::{BbBlock, parse_bbcode};
pub(crate) use pane::PreviewPane;

use crate::diff::ModPreviewData;
use crate::safety::{EvidenceTone, SafetyReport};
use crate::ui::app::{PreviewSlot, ProgressionApp};
use crate::ui::grid::render_safety_indicator;
use crate::ui::theme::{Round, Shape, Sides, change_icon, flat, icon, metal, palette};
use crate::ui::widgets::icon_button;
use chrono::{DateTime, Utc};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

const MAX_CACHED_BANNERS: usize = 8;

struct CachedBanner {
    item: ImageCacheItem,
    last_used: u64,
}

/// Bounded LRU `ImageCache` for preview banners so scrolling through hundreds
/// of mods (including 1080p DLC `Preview.png`s) never accumulates unbounded
/// decoded RGBA bitmaps or GPU textures.
pub(crate) struct PreviewImageCache {
    entries: HashMap<u64, CachedBanner>,
    clock: u64,
}

impl PreviewImageCache {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            entries: HashMap::with_capacity(MAX_CACHED_BANNERS + 1),
            clock: 0,
        });
        cx.observe_release(&entity, |cache, cx| {
            for (_, entry) in cache.entries.drain() {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }
}

impl ImageCache for PreviewImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let mut hasher = DefaultHasher::new();
        resource.hash(&mut hasher);
        let key = hasher.finish();

        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = tick;
            return entry.item.use_image(window);
        }

        while self.entries.len() >= MAX_CACHED_BANNERS {
            let Some(&oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key)
                && let Some(Ok(image)) = evicted.item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }

        let item = ImageCacheItem::new(resource, cx);
        let result = item.use_image(window);
        self.entries.insert(
            key,
            CachedBanner {
                item,
                last_used: tick,
            },
        );
        result
    }
}

impl ProgressionApp {
    pub(crate) fn render_preview(&self, slot: PreviewSlot, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let state = self.preview_state(slot);
        let pane = v_flex()
            .size_full()
            .bg(p.surface)
            .border_l_1()
            .border_color(p.border_subtle);
        let Some(data) = state.shown.as_ref() else {
            let has_rows = match slot {
                PreviewSlot::Main => !self.grids.get(self.tab.grid()).order.is_empty(),
                PreviewSlot::Entire => !self.grids.get(crate::ui::state::GridKind::Entire).order.is_empty(),
            };
            return pane.child(render_empty(has_rows)).into_any_element();
        };
        let loading = data
            .workshop_id
            .is_some_and(|w| self.loading_meta_wids.contains(&w));
        let slug = match slot {
            PreviewSlot::Main => "main",
            PreviewSlot::Entire => "entire",
        };

        let content = v_flex()
            .id(ElementId::Name(format!("preview-scroll-{slug}").into()))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_4()
            .child(render_banner(
                self.banner_image(data),
                loading,
                self.preview_image_cache.clone(),
            ))
            .child(self.render_title_row(slot, data, cx))
            .children(render_safety_card(data.safety.as_deref()))
            .children(render_warnings(data))
            .child(render_properties(data))
            .children(self.render_dependencies(slot, data, cx))
            .child(render_description(&state.parsed_description, loading))
            // Content eases in when the previewed mod changes; the pane itself stays put.
            .with_animation(
                ElementId::Name(format!("preview-{slug}-{}", data.key).into()),
                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                |el, t| el.opacity(0.45 + 0.55 * t),
            );
        pane.child(content).into_any_element()
    }

    fn render_title_row(
        &self,
        slot: PreviewSlot,
        data: &ModPreviewData,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette();
        let change = data.change_kind;
        let state = self.preview_state(slot);
        let show_nav = state.can_go_back() || state.can_go_forward();
        let can_back = state.can_go_back();
        let can_forward = state.can_go_forward();

        let nav_buttons = show_nav.then(|| {
            h_flex()
                .gap_0p5()
                .items_center()
                .child(
                    icon_button(
                        ElementId::Name(format!("preview-back-{slot:?}").into()),
                        icon::BACK,
                        "Back (Mouse Back / Alt+Left)",
                        None,
                        can_back,
                    )
                    .when(can_back, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_preview_back(slot, cx);
                        }))
                    }),
                )
                .child(
                    icon_button(
                        ElementId::Name(format!("preview-fwd-{slot:?}").into()),
                        icon::FORWARD,
                        "Forward (Mouse Forward / Alt+Right)",
                        None,
                        can_forward,
                    )
                    .when(can_forward, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_preview_forward(slot, cx);
                        }))
                    }),
                )
        });

        let workshop = data.workshop_url.clone().map(|url| {
            icon_button(
                ElementId::Name(format!("preview-open-{slot:?}").into()),
                icon::EXTERNAL,
                "Open in Steam Workshop",
                None,
                true,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_workshop_or_external_url(&url, cx);
            }))
        });

        let open_entire = (slot == PreviewSlot::Main
            && self
                .snapshot
                .active
                .iter()
                .any(|a| a.preview_key == data.key))
        .then(|| {
            let key = data.key.clone();
            h_flex()
                .id(ElementId::Name(format!("preview-open-entire-{}", data.key).into()))
                .mt_1()
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .self_start()
                .round(Round::CONTROL)
                .border_1()
                .border_color(p.border)
                .bg(p.surface_raised)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_muted)
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(p.surface_hover)
                        .border_color(p.border_strong)
                        .text_color(p.text)
                })
                .child(metal(icon::LIST, px(12.)).opacity(0.85))
                .child("Open in Entire List")
                .tooltip(|window, cx| {
                    Tooltip::new("Locate this mod in the Entire List").build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_mod_in_entire_list(&key, window, cx);
                }))
        });

        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pt_1()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(data.title.clone()),
                    )
                    .children(nav_buttons)
                    .children(workshop),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(p.text_muted)
                    .when_some(change, |el, kind| el.child(change_icon(kind, px(14.))))
                    .child(data.status_label.clone())
                    .child(div().text_color(p.text_subtle).child("·"))
                    .child(data.source_label.clone()),
            )
            .children(open_entire)
    }

    fn render_dependencies(
        &self,
        slot: PreviewSlot,
        data: &ModPreviewData,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if data.dependencies.is_empty() {
            return None;
        }
        let p = palette();
        let slug = match slot {
            PreviewSlot::Main => "main",
            PreviewSlot::Entire => "entire",
        };
        let pills: Vec<AnyElement> = data
            .dependencies
            .iter()
            .enumerate()
            .map(|(i, dep)| {
                let in_app = self.has_package(&dep.package_id);
                let has_url = dep
                    .steam_workshop_url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty());
                let clickable = in_app || has_url;
                let label = dep
                    .display_name
                    .clone()
                    .unwrap_or_else(|| dep.package_id.clone());
                let tip = if in_app {
                    format!("Preview {label} (Mouse Back returns)")
                } else if has_url {
                    format!("Open {label} in Steam Workshop")
                } else {
                    dep.package_id.clone()
                };
                let dep_cloned = dep.clone();
                h_flex()
                    .id(ElementId::Name(format!("dep-{slug}-{}-{i}", data.key).into()))
                    .px_2()
                    .py_0p5()
                    .gap_1()
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if in_app { p.border } else { p.warning.opacity(0.45) })
                    .text_xs()
                    .text_color(if in_app { p.text_muted } else { p.warning })
                    .child(label)
                    .when(!in_app && has_url, |el| {
                        el.child(flat(icon::EXTERNAL, px(10.), p.warning))
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .when(clickable, |el| {
                        el.cursor_pointer()
                            .hover(move |s| {
                                s.bg(p.wash_selected)
                                    .border_color(p.border_strong)
                                    .text_color(p.text)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.navigate_to_dependency(slot, &dep_cloned, cx);
                            }))
                    })
                    .into_any_element()
            })
            .collect();

        Some(
            v_flex()
                .gap_2()
                .child(section_title(icon::DEPENDENCIES, "Dependencies"))
                .child(h_flex().flex_wrap().gap_1().children(pills)),
        )
    }
}

fn render_empty(has_rows: bool) -> impl IntoElement {
    let p = palette();
    if !has_rows {
        return v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(metal(icon::SPARKLES, px(24.)).opacity(0.45))
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_subtle)
                    .child("Nothing to preview"),
            );
    }
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .child(metal(icon::SPARKLES, px(28.)).opacity(0.8))
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child("Hover a mod to preview it"),
        )
        .child(
            div()
                .text_xs()
                .text_center()
                .text_color(p.text_muted)
                .child("Click a row to keep its preview while you look around"),
        )
}

/// Where the banner artwork comes from right now.
pub(crate) enum BannerImage {
    /// No artwork for this mod.
    None,
    /// A mid-size copy is being made; the frame stays empty for those few ms.
    Pending,
    Ready(std::path::PathBuf),
}

/// State of one banner copy, keyed by the source image path.
pub(crate) enum BannerThumb {
    Pending,
    Ready(std::path::PathBuf),
}

impl ProgressionApp {
    /// Resolves the banner to a copy no larger than 768×432, queuing one when
    /// needed, so a full-size `Preview.png` never becomes a GPU texture here.
    fn banner_image(&self, data: &ModPreviewData) -> BannerImage {
        let Some(src) = data.preview_image_path.as_ref() else {
            return BannerImage::None;
        };
        let mut map = self.banner_thumbs.borrow_mut();
        match map.get(src) {
            Some(BannerThumb::Ready(path)) if path.is_file() => {
                BannerImage::Ready(path.clone())
            }
            Some(BannerThumb::Pending) => BannerImage::Pending,
            Some(BannerThumb::Ready(_)) | None => {
                let job = crate::ui::discovery::CarouselThumbJob {
                    target: crate::ui::discovery::ThumbTarget::Banner(src.clone()),
                    source_path: src.clone(),
                    cache_dir: self.dirs.banner_thumbs_dir.clone(),
                };
                if self.carousel_thumb_tx.try_send(job).is_ok() {
                    map.insert(src.clone(), BannerThumb::Pending);
                    BannerImage::Pending
                } else {
                    BannerImage::Ready(src.clone())
                }
            }
        }
    }
}

fn render_banner(
    image: BannerImage,
    loading: bool,
    banner_cache: Entity<PreviewImageCache>,
) -> AnyElement {
    let p = palette();
    let frame = div()
        .w_full()
        .h(px(172.))
        .flex_none()
        .round(Round::CARD)
        .overflow_hidden()
        .border_1()
        .border_color(p.border)
        .bg(p.surface_raised);
    match image {
        BannerImage::Pending => frame.into_any_element(),
        BannerImage::Ready(path) => frame
            .child(
                image_cache(banner_cache)
                    .size_full()
                    .child(
                        img(path)
                            .size_full()
                            // An image is a fill too: concentric with the frame.
                            .flush(Round::CARD, Sides::ALL)
                            .object_fit(ObjectFit::Cover),
                    ),
            )
            .into_any_element(),
        BannerImage::None => {
            let placeholder = frame
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(metal(icon::IMAGE_MISSING, px(22.)).opacity(0.5))
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_subtle)
                        .child(if loading { "Loading preview" } else { "No preview image" }),
                );
            if loading {
                placeholder
                    .with_animation(
                        "banner-loading",
                        Animation::new(Duration::from_millis(1200))
                            .repeat()
                            .with_easing(pulsating_between(0.5, 1.0)),
                        |el, t| el.opacity(t),
                    )
                    .into_any_element()
            } else {
                placeholder.into_any_element()
            }
        }
    }
}

fn render_safety_card(report: Option<&SafetyReport>) -> Option<impl IntoElement> {
    let report = report?;
    let p = palette();
    let scope_text = match &report.checked_save {
        Some(name) => format!("Checked against {name}"),
        None => "Static analysis only".to_string(),
    };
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
                                    .child(scope_text),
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
            .child(
                v_flex().gap_1().children(report.evidence.iter().map(move |item| {
                    let (dot_color, text_color) = match item.tone {
                        EvidenceTone::Good => (p.safety_safe, p.text_muted),
                        EvidenceTone::Note => (p.text_subtle, p.text_muted),
                        EvidenceTone::Warn => (p.safety_risky, p.text),
                        EvidenceTone::Danger => (p.safety_unsafe, p.text),
                    };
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
                                .line_height(relative(1.4))
                                .text_color(text_color)
                                .child(item.text.clone()),
                        )
                })),
            ),
    )
}

fn render_warnings(data: &ModPreviewData) -> Option<impl IntoElement> {
    if data.warnings.is_empty() {
        return None;
    }
    let p = palette();
    Some(
        v_flex()
            .gap_1p5()
            .p_3()
            .round(Round::BUTTON)
            .bg(p.warning_wash)
            .children(data.warnings.iter().map(move |w| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(flat(icon::WARNING, px(13.), p.warning).mt(px(2.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(p.warning)
                            .child(w.clone()),
                    )
            })),
    )
}

fn render_properties(data: &ModPreviewData) -> impl IntoElement {
    let p = palette();
    let mut props: Vec<(&'static str, &'static str, String)> = Vec::new();
    if let Some(author) = data.author.as_ref().filter(|a| !a.is_empty()) {
        props.push((icon::AUTHOR, "Author", author.clone()));
    }
    if let Some(size) = data.file_size {
        props.push((icon::SIZE, "Size", format_bytes(size)));
    }
        if let Some(ts) = data.time_updated {
        props.push((icon::CALENDAR, "Last updated", format_date(ts)));
    }
    if let Some(subs) = data.subscriptions {
        props.push((icon::SUBSCRIBERS, "Subscribers", format_compact_count(subs)));
    }
    if !data.supported_versions.is_empty() {
        props.push((icon::VERSIONS, "RimWorld", data.supported_versions.join(", ")));
    }
    if let Some(wid) = data.workshop_id {
        props.push((icon::ID, "Workshop ID", wid.to_string()));
    }
    if let Some(pkg) = &data.package_id {
        props.push((icon::WORKSHOP, "Package", pkg.clone()));
    }
    if !data.tags.is_empty() {
        let tags: Vec<&str> = data.tags.iter().take(6).map(String::as_str).collect();
        props.push((icon::VERSIONS, "Tags", tags.join(", ")));
    }
    v_flex()
        .round(Round::BUTTON)
        .border_1()
        .border_color(p.border_subtle)
        .children(props.into_iter().enumerate().map(move |(i, (glyph, label, value))| {
            h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .when(i > 0, |el| el.border_t_1().border_color(p.border_subtle))
                .child(metal(glyph, px(13.)).opacity(0.75))
                .child(
                    div()
                        .w(px(84.))
                        .flex_none()
                        .text_xs()
                        .text_color(p.text_subtle)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.text)
                        .child(value),
                )
        }))
}

fn section_title(glyph: &'static str, title: &'static str) -> impl IntoElement {
    let p = palette();
    h_flex()
        .gap_1p5()
        .items_center()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_muted)
        .child(metal(glyph, px(12.)).opacity(0.75))
        .child(title)
}

fn render_description(blocks: &[BbBlock], loading: bool) -> impl IntoElement {
    let p = palette();
    let body = if blocks.is_empty() {
        vec![
            div()
                .text_xs()
                .text_color(p.text_subtle)
                .child(if loading {
                    "Fetching the description from the Workshop"
                } else {
                    "No description"
                })
                .into_any_element(),
        ]
    } else {
        blocks
            .iter()
            .take(60)
            .map(|block| match block {
                BbBlock::Heading(h) => div()
                    .pt_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child(h.clone())
                    .into_any_element(),
                BbBlock::Paragraph(text) => div()
                    .text_xs()
                    .line_height(relative(1.5))
                    .text_color(p.text_muted)
                    .child(text.clone())
                    .into_any_element(),
                BbBlock::Bullet(text) => h_flex()
                    .items_start()
                    .gap_2()
                    .child(div().mt(px(7.)).size(px(3.)).rounded_full().bg(p.text_subtle))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .line_height(relative(1.45))
                            .text_color(p.text_muted)
                            .child(text.clone()),
                    )
                    .into_any_element(),
                BbBlock::Quote(text) => div()
                    .pl_2()
                    .border_l_2()
                    .border_color(p.border_strong)
                    .text_xs()
                    .text_color(p.text_subtle)
                    .child(text.clone())
                    .into_any_element(),
                BbBlock::Divider => div()
                    .h(px(1.))
                    .w_full()
                    .my_1()
                    .bg(p.border_subtle)
                    .into_any_element(),
            })
            .collect()
    };
    v_flex()
        .gap_2()
        .child(section_title(icon::DESCRIPTION, "Description"))
        .children(body)
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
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

pub fn format_date(unix_seconds: i64) -> String {
    DateTime::<Utc>::from_timestamp(unix_seconds, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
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

#[cfg(test)]
mod tests {
    use super::{format_bytes, format_compact_count, format_date};

    #[test]
    fn formats_sizes_dates_and_counts() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_compact_count(15_300), "15.3k");
    }
}
