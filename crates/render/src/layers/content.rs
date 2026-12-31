//! Evaluate the shutter once. Keep the less expensive of evaluated geometry
//! and painted pixels until we know the union's exact fractional origin.

use super::{Buf, EvalCtx, Image, Layer, LayerSource, Mat3, Renderer, SourceWindow, Tick, cache, vec2};
use effectcraft_raster::Sampling;

pub(crate) trait Artwork: Sized + 'static {
    fn paint(self, size: [u32; 2], offset: [f64; 2], scale: f64, cache: Option<&crate::LayerCache>) -> Image;
    fn estimated_bytes(&self) -> usize;
}

pub(crate) struct Plan<T> {
    window: SourceWindow,
    art: Option<T>,
}

impl<T: Artwork> Plan<T> {
    pub(crate) fn new(art: T, (w, h, offset): (u32, u32, [f64; 2]), scale: f64) -> Self {
        Self { window: SourceWindow { size: [w, h], offset, scale }, art: Some(art) }
    }

    pub(crate) fn empty(scale: f64) -> Self {
        Self { window: SourceWindow { size: [1, 1], offset: [0.0; 2], scale }, art: None }
    }

    pub(crate) fn render(self, cache: Option<&crate::LayerCache>) -> Buf {
        let SourceWindow { size, offset, scale } = self.window;
        let img = self.art.map_or_else(|| Image::new(1, 1), |art| art.paint(size, offset, scale, cache));
        Buf { img, offset, scale }
    }

    fn sample(self, defer: bool, cache: Option<&crate::LayerCache>) -> Sample {
        self.sample_with(defer, cache, |art| art.estimated_bytes())
    }

    fn sample_with(mut self, defer: bool, cache: Option<&crate::LayerCache>, estimate: impl FnOnce(&mut T) -> usize) -> Sample {
        let window = self.window;
        let [w, h] = window.size;
        let pixels = (w as usize).saturating_mul(h as usize).saturating_mul(size_of::<effectcraft_raster::Px>());
        // Avoid retaining a complex vector scene for a thumbnail. Require
        // substantial savings to cover unpriced capacity and allocator overhead.
        let source = if defer && pixels >= 64 * 1024 && self.art.as_mut().is_some_and(|art| estimate(art) < pixels / 4) {
            Source::Deferred(Box::new(move |cache| self.render(cache)))
        } else {
            Source::Ready(self.render(cache))
        };
        Sample { window, source }
    }
}

type Paint = Box<dyn FnOnce(Option<&crate::LayerCache>) -> Buf>;

enum Source {
    Ready(Buf),
    Deferred(Paint),
}

pub(crate) struct Sample {
    window: SourceWindow,
    source: Source,
}

impl Sample {
    pub(crate) fn render(self, cache: Option<&crate::LayerCache>) -> Buf {
        match self.source {
            Source::Ready(buf) => buf,
            Source::Deferred(paint) => paint(cache),
        }
    }
}

impl Plan<crate::text::TextGeom> {
    fn text_sample(self, defer: bool, cache: Option<&crate::LayerCache>, allow_styled: bool) -> Sample {
        if !defer || !self.art.as_ref().is_some_and(crate::text::TextGeom::is_styled) {
            return self.sample(defer, cache);
        }
        let mut retained = None;
        let sample = self.sample_with(allow_styled, cache, |g| {
            let bytes = g.compact_for_shutter();
            retained = Some(bytes);
            bytes
        });
        let outcome = match (&sample.source, retained) {
            (Source::Deferred(_), _) => "deferred",
            _ if !allow_styled => "disabled",
            (_, None) => "small",
            _ => "geometry",
        };
        let [w, h] = sample.window.size;
        log::trace!(target: "effectcraft_cover", "cpu_styled_shutter outcome={outcome} width={w} height={h} plan_bytes={}", retained.unwrap_or(0));
        sample
    }
}

impl Renderer<'_> {
    pub(crate) fn content_sample(&self, ctx: &EvalCtx, layer: &Layer, defer: bool) -> Option<Sample> {
        match layer.source {
            LayerSource::Text => {
                // An Expression Selector evaluates per character. Its extra
                // reads are not represented by the instantaneous layer key.
                if cache::per_character_expressions(layer)
                    && let Some(log) = self.reads
                {
                    log.mark_unkeyed();
                }
                static STYLED: std::sync::LazyLock<bool> =
                    std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_STYLED_SHUTTER").is_some_and(|v| v == "1"));
                let plan = crate::text::prepare_in(&self.with_reads(ctx), layer, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer));
                Some(plan.text_sample(defer, self.cache_to_keep(), defer && *STYLED))
            }
            LayerSource::Shape => {
                let contents = layer.props.sub("contents")?;
                Some(
                    crate::shapes::prepare_in(ctx, layer, contents, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer))
                        .sample(defer, self.cache_to_keep()),
                )
            }
            _ => None,
        }
    }

    /// Content blur, before masks and placement. Both source kinds supply
    /// evaluated geometry and a window from the same layout operation.
    pub(crate) fn blurred_source(&self, ctx: &EvalCtx, layer: &Layer, times: &[Tick]) -> Option<Buf> {
        let samples: Vec<_> = times.iter().filter_map(|t| self.content_sample(&ctx.at(*t), layer, true)).collect();
        self.accumulate_samples(ctx, layer, samples)
    }

    fn accumulate_samples(&self, ctx: &EvalCtx, layer: &Layer, samples: Vec<Sample>) -> Option<Buf> {
        samples.first()?;
        let Some(SourceWindow { size: [w, h], offset: off, scale }) = SourceWindow::union(samples.iter().map(|s| s.window)) else {
            log::trace!(target: "effectcraft_cover", "cpu_content_shutter outcome=center_fallback samples={}", samples.len());
            drop(samples);
            return self.source(ctx, layer);
        };
        let mut acc = Image::new(w, h);
        let k = 1.0 / samples.len() as f32;
        // Sample order is part of the f32 result. Drop the source before
        // painting the next one, including when the plan was already painted.
        for sample in samples {
            if self.abandoned() {
                break;
            }
            let b = self.authored(sample.render(self.cache_to_keep()));
            let m = Mat3::translate(vec2(off[0] - b.offset[0], off[1] - b.offset[1]));
            effectcraft_raster::accumulate_warp(&mut acc, &b.img, &m, Sampling::Bilinear, k);
        }
        Some(Buf { img: acc, offset: off, scale })
    }
}

#[cfg(test)]
mod tests;
