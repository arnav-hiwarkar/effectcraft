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
        let window = self.window;
        let [w, h] = window.size;
        let pixels = (w as usize).saturating_mul(h as usize).saturating_mul(size_of::<effectcraft_raster::Px>());
        // Avoid retaining a complex vector scene for a thumbnail. Require
        // substantial savings to cover unpriced capacity and allocator overhead.
        let source = if defer && pixels >= 64 * 1024 && self.art.as_ref().is_some_and(|art| art.estimated_bytes() < pixels / 4) {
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
                Some(crate::text::prepare_in(&self.with_reads(ctx), layer, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer)).sample(defer, self.cache_to_keep()))
            }
            LayerSource::Shape => {
                let contents = layer.props.sub("contents")?;
                Some(crate::shapes::prepare_in(ctx, layer, contents, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer)).sample(defer, self.cache_to_keep()))
            }
            _ => None,
        }
    }

    /// Content blur, before masks and placement. Both source kinds supply
    /// evaluated geometry and a window from the same layout operation.
    pub(crate) fn blurred_source(&self, ctx: &EvalCtx, layer: &Layer, times: &[Tick]) -> Option<Buf> {
        let samples: Vec<_> = times.iter().filter_map(|t| self.content_sample(&ctx.at(*t), layer, true)).collect();
        let scale = samples.first()?.window.scale;
        let off = [0, 1].map(|i| samples.iter().map(|b| b.window.offset[i]).fold(f64::MIN, f64::max));
        let extent = |i: usize| samples.iter().map(|b| off[i] - b.window.offset[i] + b.window.size[i] as f64).fold(0.0, f64::max).ceil();
        let (w, h) = (extent(0), extent(1));
        if samples.iter().any(|b| (b.window.scale - scale).abs() > 1e-9) || !(w * h).is_finite() || w * h > (1u64 << 26) as f64 {
            drop(samples);
            return self.source(ctx, layer);
        }
        let mut acc = Image::new(w as u32, h as u32);
        let k = 1.0 / samples.len() as f32;
        // Sample order is part of the f32 result. Drop the source before
        // painting the next one, including when the plan was already painted.
        for sample in samples {
            let b = self.authored(sample.render(self.cache_to_keep()));
            let m = Mat3::translate(vec2(off[0] - b.offset[0], off[1] - b.offset[1]));
            effectcraft_raster::accumulate_warp(&mut acc, &b.img, &m, Sampling::Bilinear, k);
        }
        Some(Buf { img: acc, offset: off, scale })
    }
}

#[cfg(test)]
mod tests;
