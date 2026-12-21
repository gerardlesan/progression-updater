use super::model::{DiscoveryState, IMAGE_FADE_S, TileRect};
use super::{
    AUTHOR_SIZE, DiscoveryCarousel, TEXT_PAD_X, TILE, TITLE_SIZE, TileText, WARM_PER_FRAME, mix,
    smoothstep, text_run,
};
use crate::ui::theme::{Round, Sides, palette};
use gpui_kit::*;

impl DiscoveryCarousel {
    pub(super) fn ensure_text_entry(
        &mut self,
        r: &TileRect,
        base_w: f32,
        base_font: &Font,
        title_font: &Font,
        cx: &App,
    ) -> &mut TileText {
        let width = base_w - TEXT_PAD_X * 2.0;
        let cand = self.state.candidate(r.cand);
        let truncate = |text: &str, font: &Font, size: f32| -> SharedString {
            if text.is_empty() {
                return SharedString::default();
            }
            let text = SharedString::from(text.to_string());
            let run = text_run(text.len(), font.clone(), gpui_kit::black());
            let mut wrapper = cx.text_system().line_wrapper(font.clone(), px(size));
            wrapper
                .truncate_line(text, px(width), "…", &[run], TruncateFrom::End)
                .0
        };
        let entry = self.texts.entry(r.id).or_insert_with(|| TileText {
            width: -1.0,
            title: SharedString::default(),
            author: SharedString::default(),
            title_line: None,
            author_line: None,
        });
        if entry.width != width {
            entry.width = width;
            entry.title = truncate(&cand.title, title_font, TITLE_SIZE);
            entry.author = truncate(&cand.author, base_font, AUTHOR_SIZE);
            entry.title_line = None;
            entry.author_line = None;
        }
        entry
    }
}

pub(super) struct TilePaintCtx<'a> {
    pub(super) base_w: f32,
    pub(super) dim: f32,
    pub(super) t: f64,
    pub(super) base_font: &'a Font,
    pub(super) title_font: &'a Font,
}

impl DiscoveryCarousel {
    fn paint_tile_labels(
        &mut self,
        r: &TileRect,
        inner: Bounds<Pixels>,
        ctx: &TilePaintCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = palette();
        let f = r.focus;
        let reveal = smoothstep(((f - 0.2) / 0.7).clamp(0.0, 1.0));
        let title_bucket = (f.clamp(0.0, 1.0) * 20.0).round() as u8;
        let author_bucket = (reveal.clamp(0.0, 1.0) * 20.0).round() as u8;
        let base_y = inner.bottom() - px(9.);
        let text_x = inner.origin.x + px(TEXT_PAD_X);
        let entry = self.ensure_text_entry(r, ctx.base_w, ctx.base_font, ctx.title_font, cx);

        if !entry.title.is_empty() {
            let title_y = base_y - px(16.) - px((14. * reveal).round());
            if entry.title_line.as_ref().is_none_or(|(b, _)| *b != title_bucket) {
                let opacity = 0.86 + 0.14 * (f32::from(title_bucket) / 20.0);
                let run = text_run(entry.title.len(), ctx.title_font.clone(), p.text.opacity(opacity));
                let shaped = window.text_system().shape_line(
                    entry.title.clone(),
                    px(TITLE_SIZE),
                    &[run],
                    None,
                );
                entry.title_line = Some((title_bucket, shaped));
            }
            if let Some((_, line)) = &entry.title_line {
                let _ = line.paint(point(text_x, title_y), px(16.), TextAlign::Left, None, window, cx);
            }
        }
        if reveal > 0.01 && !entry.author.is_empty() {
            if entry.author_line.as_ref().is_none_or(|(b, _)| *b != author_bucket) {
                let opacity = f32::from(author_bucket) / 20.0;
                let run = text_run(entry.author.len(), ctx.base_font.clone(), p.text_muted.opacity(opacity));
                let shaped = window.text_system().shape_line(
                    entry.author.clone(),
                    px(AUTHOR_SIZE),
                    &[run],
                    None,
                );
                entry.author_line = Some((author_bucket, shaped));
            }
            if let Some((_, line)) = &entry.author_line {
                let _ = line.paint(point(text_x, base_y - px(14.)), px(14.), TextAlign::Left, None, window, cx);
            }
        }
    }

    pub(super) fn paint_tile(
        &mut self,
        r: &TileRect,
        image: Option<std::sync::Arc<RenderImage>>,
        ctx: &TilePaintCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = palette();
        let f = r.focus;
        let s = r.select;
        let dim = ctx.dim;
        let t = ctx.t;
        let bounds = Bounds::new(
            point(self.origin.x + px(r.x), self.origin.y + px(r.y)),
            size(px(r.w), px(r.h)),
        );
        let inner = Round::inset(bounds);
        let radius = TILE.outer();
        let inner_radius = TILE.inner();

        if f > 0.01 {
            let halo = 0.2 + 0.16 * s;
            window.paint_drop_shadows(
                bounds,
                Corners::all(radius),
                &[
                    BoxShadow {
                        color: hsla(0.0, 0.0, 0.0, 0.52 * f),
                        offset: point(px(0.), px(8. * f)),
                        blur_radius: px(18.),
                        spread_radius: px(0.),
                        inset: false,
                    },
                    BoxShadow {
                        color: hsla(215. / 360., 0.25, 0.92, halo * f),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(10.),
                        spread_radius: px(1. + s),
                        inset: false,
                    },
                ],
            );
        }

        window.paint_quad(fill(bounds, p.surface_raised).corner_radii(radius));

        if let Some(image) = image {
            let _ = window.paint_image(inner, inner, Corners::all(inner_radius), image, 0, false);
            let alpha = DiscoveryState::image_alpha_at(r.image_ready_at, t);
            if alpha < 1.0 {
                window.paint_quad(
                    fill(inner, p.surface_raised.opacity(1.0 - alpha)).corner_radii(inner_radius),
                );
            }
        }

        let scrim_h = (r.h * 0.58).round();
        let scrim = Bounds::new(
            point(inner.origin.x, inner.bottom() - px(scrim_h)),
            size(inner.size.width, px(scrim_h)),
        );
        window.paint_quad(
            fill(
                scrim,
                linear_gradient(
                    180.,
                    linear_color_stop(hsla(0., 0., 0.03, 0.0), 0.0),
                    linear_color_stop(hsla(0., 0., 0.03, 0.9), 1.0),
                ),
            )
            .corner_radii(TILE.flush(Sides::BOTTOM)),
        );

        self.paint_tile_labels(r, inner, ctx, window, cx);

        // Specular sheen across the top edge.
        if f > 0.02 {
            let sheen = Bounds::new(
                point(inner.origin.x + px(14.), inner.origin.y),
                size(inner.size.width - px(28.), px(1.)),
            );
            window.paint_quad(fill(
                sheen,
                linear_gradient(
                    90.,
                    linear_color_stop(hsla(215. / 360., 0.2, 0.98, 0.04 * f), 0.0),
                    linear_color_stop(hsla(215. / 360., 0.2, 1.0, 0.42 * f), 1.0),
                ),
            ));
        }

        // Border, warming from the plain hairline to silver.
        let silver = mix(
            hsla(215. / 360., 0.16, 0.88, 0.8),
            hsla(215. / 360., 0.22, 0.96, 0.95),
            s,
        );
        window.paint_quad(quad(
            bounds,
            radius,
            transparent_black(),
            px(1.),
            mix(p.border, silver, f),
            BorderStyle::Solid,
        ));

        // Everything but the selected card darkens while one is selected.
        let dim_amount = dim * (1.0 - s);
        if dim_amount > 0.003 {
            window.paint_quad(
                fill(bounds, hsla(0., 0., 0.02, 0.52 * dim_amount)).corner_radii(radius),
            );
        }
    }

    /// Uploads textures of cards about to scroll in, a few per frame, so a
    /// card never enters blank or stalls a frame on a burst of uploads.
    pub(super) fn warm_offscreen(&mut self, bounds: Bounds<Pixels>, t: f64, window: &mut Window, cx: &mut Context<Self>) {
        let mut warm = std::mem::take(&mut self.warm);
        self.state.offscreen_unwarmed(&mut warm);
        let pending: Vec<(u64, u64, std::sync::Arc<std::path::Path>)> = warm
            .iter()
            .filter_map(|&(id, cand_idx)| {
                let cand = self.state.candidate(cand_idx);
                cand.thumb.clone().map(|p| (id, cand.thumb_key, p))
            })
            .take(WARM_PER_FRAME * 4)
            .collect();
        self.warm = warm;
        if pending.is_empty() {
            return;
        }
        let offscreen = Bounds::new(bounds.origin, size(px(1.), px(1.)));
        let mut warmed = 0;
        let mut loaded_left = false;
        let mut ready_ids = Vec::new();
        self.image_cache.update(cx, |cache, cx| {
            for (id, key, path) in pending {
                if let Some(Ok(image)) = cache.load_path(key, &path, window, cx) {
                    if warmed >= WARM_PER_FRAME {
                        loaded_left = true;
                        break;
                    }
                    window.with_content_mask(
                        Some(ContentMask {
                            bounds: Bounds::new(bounds.origin, size(px(0.), px(0.))),
                        }),
                        |window| {
                            let _ = window.paint_image(
                                offscreen,
                                offscreen,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        },
                    );
                    ready_ids.push(id);
                    warmed += 1;
                }
            }
        });
        for id in ready_ids {
            // Already on the GPU: no fade-in once it glides into view.
            self.state.mark_image_ready(id, t - IMAGE_FADE_S);
        }
        if loaded_left {
            window.request_animation_frame();
        }
    }
}


