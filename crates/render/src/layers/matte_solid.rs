//! A full-cover solid needs no source raster or isolated canvas. Its
//! provider is still processed and placed by the ordinary matte renderer.
use effectcraft_raster::{Pack, Px, Sampling, Stored};
use rayon::prelude::*;

use super::{
    Arc, Buf, Canvas, Coverage, EvalCtx, Image, Layer, LayerSource, Mat3, MatteKind, Placement, PlacementBlend, Region, Renderer, SourceWindow,
    apply_matte_pixel, cache, color::PxRect, covers_canvas, vec2,
};

impl Renderer<'_> {
    pub(super) fn draw_matted_solid(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Canvas, opacity: f32) -> Option<Region> {
        if !matches!(layer.source, LayerSource::Solid { .. })
            || self.opts.backend != crate::Backend::Cpu
            || self.whole_raster
            || self.profile.is_some()
            || self.pipe.to_blend().is_some()
            || layer.switches.collapse
            || layer.layer_styles().is_some()
            || layer.masks().is_some_and(|g| !g.children.is_empty())
            || layer.effects().is_some_and(|g| !g.children.is_empty())
            || !self.independent_2d(ctx, layer)
            || cache::has_expression(&layer.props)
            || (self.clip.is_some() && (layer.blend_mode.is_stencil() || layer.preserve_transparency))
        {
            return None;
        }
        let (provider, kind) = self.track_matte(ctx, layer)?;
        let grid = self.solid_grid(layer)?;
        let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
        let pl = self.window_placement(ctx, layer, window);
        let size = (canvas.width, canvas.height);
        let pixel = constant_landing(&pl, grid.pixel, window.size, size)?;
        // No decline after evaluating the provider. It may contain expressions.
        let (image, x, y) = self.matte_landing(ctx, provider, size);
        let mask = Coverage::placed(image, x, y);
        let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
        let canvas_rect = PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        let view = self.clip.map_or(canvas_rect, |r| r.intersect(canvas_rect));
        let area = if inverted || layer.blend_mode.is_stencil() { view } else { mask.rect().intersect(view) };
        if !layer.preserve_transparency && (area.x0 == area.x1 || area.y0 == area.y1) {
            return Some(Region::Empty);
        }
        // The deferred compositor can carry a small positive patch all
        // the way to the movie sink without allocating even a byte canvas.
        if !inverted
            && !layer.preserve_transparency
            && !layer.blend_mode.is_stencil()
            && self.clip.is_none()
            && self.pipe.levels == Some(255.0)
            && (0.0..=1.0).contains(&opacity)
            && mask.image.data.len() as u64 <= u64::from(size.0) * u64::from(size.1) / 8
            && canvas.byte_rows(Pack::Premultiplied).is_some()
        {
            let mut img = mask.image;
            img.data.par_iter_mut().with_min_len(4096).for_each(|q| {
                let mut p = pixel;
                apply_matte_pixel(&mut p, *q, kind);
                *q = p;
            });
            let buf = Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 });
            let placement = Placement {
                matrices: vec![Mat3::translate(vec2(f64::from(x), f64::from(y)))],
                sampling: Sampling::Nearest,
                seed: pl.seed,
            };
            let blend = PlacementBlend { mode: layer.blend_mode, opacity, quantize: self.pipe.levels };
            if let Some(plan) = self.later((&buf, None), canvas, &placement, blend, Region::Rect(area)) {
                if let Some(warp) = plan {
                    canvas.draw(*warp);
                }
                return Some(Region::Empty);
            }
            canvas.image().blend_from_at(&buf.img, x, y, layer.blend_mode, opacity, pl.seed);
            return Some(Region::Rect(area));
        }
        let fill = Fill { mask, kind, pixel, layer, opacity, inverted };
        // An empty positive provider still matters for Preserve if the
        // backdrop alpha is nonfinite. A stored byte alpha is always finite.
        if self.pipe.levels == Some(255.0)
            && let Some((window, bytes)) = canvas.byte_window_for(area)
        {
            fill.bytes(bytes, window, area);
            return Some(Region::Empty);
        }
        let image = canvas.image();
        let area = if layer.preserve_transparency && area != view && !image.data.par_iter().all(|p| p[3].is_finite()) { view } else { area };
        if area.x0 == area.x1 || area.y0 == area.y1 {
            return Some(Region::Empty);
        }
        image.rows_mut().skip(area.y0 as usize).take((area.y1 - area.y0) as usize).for_each_init(Vec::new, |src, (y, row)| {
            fill.row(&mut row[area.x0 as usize..area.x1 as usize], src, area.x0 as usize, y);
        });
        Some(Region::Rect(area))
    }
}

/// Every temporal sample must see the same constant source. A translated
/// nearest or bilinear sample can use four identical finite taps. Leave a
/// whole pixel of overscan for fractional positions on each axis.
fn constant_landing(pl: &Placement, pixel: Px, source: [u32; 2], size: (u32, u32)) -> Option<Px> {
    let inside = |shift: f64, extent: u32, view: u32| shift <= -1.0 && shift + f64::from(extent) >= f64::from(view) + 1.0;
    let covered = |m: &Mat3| {
        let [a, b, c] = m.0;
        c == [0.0, 0.0, 1.0]
            && (covers_canvas(m, source, size)
                || (matches!(pl.sampling, Sampling::Nearest | Sampling::Bilinear)
                    && a[0] == 1.0
                    && a[1] == 0.0
                    && b[0] == 0.0
                    && b[1] == 1.0
                    && inside(a[2], source[0], size.0)
                    && inside(b[2], source[1], size.1)))
    };
    let count = pl.matrices.len();
    if count == 0 || !pixel.iter().all(|v| v.is_finite()) || !pl.matrices.iter().all(covered) {
        return None;
    }
    // Whole-shift bicubic clamps negatives. A shutter adds each rounded
    // contribution in order, so even a uniform fill can differ from one pose.
    let mut sample = if pl.sampling == Sampling::Bicubic { pixel.map(|c| c.max(0.0)) } else { pixel };
    if count > 1 {
        let weight = 1.0 / count as f32;
        let delta = sample.map(|v| v * weight);
        sample = [0.0; 4];
        for _ in 0..count {
            for i in 0..4 {
                sample[i] += delta[i];
            }
        }
    }
    Some(effectcraft_raster::over_pixel([0.0; 4], sample))
}

struct Fill<'a> {
    mask: Coverage,
    kind: MatteKind,
    pixel: Px,
    layer: &'a Layer,
    opacity: f32,
    inverted: bool,
}

impl Fill<'_> {
    fn bytes(&self, bytes: &mut [[u8; 4]], window: PxRect, area: PxRect) {
        if area.x0 == area.x1 || area.y0 == area.y1 {
            return;
        }
        let stride = (window.x1 - window.x0) as usize;
        let rows = (area.y0 - window.y0) as usize * stride..(area.y1 - window.y0) as usize * stride;
        let cols = (area.x0 - window.x0) as usize..(area.x1 - window.x0) as usize;
        bytes[rows].par_chunks_mut(stride).enumerate().for_each_init(
            || (Vec::new(), Vec::new()),
            |(src, dst), (j, row)| {
                let span = &mut row[cols.clone()];
                dst.clear();
                <[u8; 4]>::read(span, dst);
                self.row(dst, src, area.x0 as usize, area.y0 as usize + j);
                <[u8; 4]>::write(span, dst, None);
            },
        );
    }

    fn row(&self, dst: &mut [Px], src: &mut Vec<Px>, x: usize, y: usize) {
        let (left, mask) = self.mask.row(y, x, dst.len());
        let exterior = if self.inverted { self.pixel } else { self.pixel.map(|v| v * 0.0) };
        src.resize(dst.len(), exterior);
        src[..left].fill(exterior);
        src[left + mask.len()..].fill(exterior);
        for (p, q) in src[left..].iter_mut().zip(mask) {
            *p = self.pixel;
            apply_matte_pixel(p, *q, self.kind);
        }
        if self.layer.preserve_transparency {
            for (p, below) in src.iter_mut().zip(dst.iter()) {
                for c in p {
                    *c *= below[3];
                }
            }
        }
        Image::blend_span(dst, src, (x, y), self.layer.blend_mode, self.opacity, self.layer.id.0 as u32);
    }
}
