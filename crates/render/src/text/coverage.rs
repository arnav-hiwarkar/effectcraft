//! Cache the exact inputs to the rasterizer after clipping and run formation.
//! Integer movement can cancel out in the patch transform. Never round the phase.

use std::sync::Arc;

use effectcraft_geom::Mat3;
use effectcraft_path::{BezPath, Join, StrokeStyle};
use effectcraft_raster::Mask;
use kurbo::PathEl;
use rayon::prelude::*;

use super::{PlacedGlyph, TextGeom, grown_coverage};
use crate::LayerCache;
use crate::raster_census::{self, Kind};

pub(crate) static RETAIN_FILLS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_RETAIN_FILLS").is_some_and(|v| v == "1"));

/// Keep the rasterizer's native coverage until the final tint and source-over.
/// Only normal, solid fills qualify. An empty sample vector means transparent.
pub(crate) struct Fill {
    samples: Arc<Vec<u8>>,
    width: usize,
}

impl Fill {
    pub(crate) fn new(paths: &[BezPath], matrix: Mat3, size: [u32; 2], rule: effectcraft_path::FillRule, cache: Option<&LayerCache>, kind: Kind) -> Self {
        let [w, h] = size;
        let draw = || {
            // Same identities the mask paths record, and only on a cache miss:
            // work a cache avoids does not appear in the census.
            match kind {
                Kind::Text => raster_census::record(kind, &(paths, 0.0f64, None::<(f64, Join)>), &matrix, &(), size),
                Kind::Shape => raster_census::record(kind, &(paths, Some(&rule), None::<(&StrokeStyle, f64)>), &matrix, &(), size),
                Kind::Mask => {}
            }
            effectcraft_path::fill_samples(paths, &matrix, w, h, rule).unwrap_or_default()
        };
        let raster = Raster { paths, matrix, size, bold: 0.0, stroke: None };
        let samples = if let Some(cache) = cache
            && let Some(mut proof) = raster.proof()
        {
            proof.push(rule as u64);
            cache.fill_samples(proof, draw)
        } else {
            Arc::new(draw())
        };
        Self { samples, width: w as usize }
    }

    pub(crate) fn paint<const PARALLEL: bool>(&self, dst: &mut effectcraft_raster::Image, at: [usize; 2], tint: impl Fn(f32) -> [f32; 4]) {
        if self.samples.is_empty() || self.width == 0 {
            return;
        }
        // Keep the caller's multiplication order. Text folds opacity into
        // alpha first, shapes multiply coverage by opacity first.
        let table: [_; 256] = std::array::from_fn(|i| tint(i as f32 / 255.0));
        let paint_row = |(out, row): (&mut [[f32; 4]], &[u8])| {
            for (d, &sample) in out[at[0]..at[0] + self.width].iter_mut().zip(row) {
                let [r, g, b, a] = table[sample as usize];
                if a > 0.0 {
                    let k = 1.0 - a;
                    *d = [r + d[0] * k, g + d[1] * k, b + d[2] * k, a + d[3] * k];
                }
            }
        };
        let stride = dst.width as usize;
        let rows = &mut dst.data[at[1] * stride..(at[1] + self.samples.len() / self.width) * stride];
        if PARALLEL && self.samples.len() >= 64 * 1024 {
            rows.par_chunks_mut(stride).zip(self.samples.par_chunks(self.width)).for_each(paint_row);
        } else {
            rows.chunks_mut(stride).zip(self.samples.chunks(self.width)).for_each(paint_row);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Raster<'a> {
    pub paths: &'a [BezPath],
    pub matrix: Mat3,
    pub size: [u32; 2],
    pub bold: f64,
    pub stroke: Option<(f64, Join)>,
}

impl Raster<'_> {
    pub(super) fn draw(&self) -> Mask {
        let Self { paths, matrix, size: [w, h], bold, stroke } = *self;
        raster_census::record(Kind::Text, &(paths, bold, stroke), &matrix, &(), [w, h]);
        let Some((width, join)) = stroke else { return grown_coverage(paths, &matrix, w, h, bold) };
        if bold > 0.0 {
            // The stroke of the bold outline is the band between its grown and shrunk edges.
            let half = width / 2.0;
            let mut outer = grown_coverage(paths, &matrix, w, h, bold + half);
            let inner = grown_coverage(paths, &matrix, w, h, bold - half);
            for (o, i) in outer.data.iter_mut().zip(&inner.data) {
                *o = o.min(1.0 - i);
            }
            outer
        } else {
            let style = StrokeStyle { width, join, ..Default::default() };
            effectcraft_path::stroke_coverage(paths, &style, &matrix, w, h)
        }
    }

    pub(super) fn proof(&self) -> Option<Vec<u64>> {
        // Avoid copying arbitrary amounts of geometry or retaining enormous one-off patches.
        let [w, h] = self.size;
        if u64::from(w) * u64::from(h) > 2 << 20 || self.paths.len() > 4096 {
            return None;
        }
        let elements = self.paths.iter().try_fold(0usize, |n, p| n.checked_add(p.elements().len()))?;
        if elements > 4096 {
            return None;
        }
        let mut bits = Vec::with_capacity(15 + self.paths.len() + 4 * elements);
        bits.extend([u64::from(w), u64::from(h), self.bold.to_bits()]);
        bits.extend(self.matrix.0.into_iter().flatten().map(f64::to_bits));
        match self.stroke {
            Some((width, join)) => bits.extend([1, width.to_bits(), join as u64]),
            None => bits.push(0),
        }
        for path in self.paths {
            bits.push(path.elements().len() as u64);
            for &el in path.elements() {
                match el {
                    PathEl::MoveTo(p) => bits.extend([0, p.x.to_bits(), p.y.to_bits()]),
                    PathEl::LineTo(p) => bits.extend([1, p.x.to_bits(), p.y.to_bits()]),
                    PathEl::QuadTo(p, q) => bits.extend([2, p.x.to_bits(), p.y.to_bits(), q.x.to_bits(), q.y.to_bits()]),
                    PathEl::CurveTo(p, q, r) => bits.extend([3, p.x.to_bits(), p.y.to_bits(), q.x.to_bits(), q.y.to_bits(), r.x.to_bits(), r.y.to_bits()]),
                    PathEl::ClosePath => bits.push(4),
                }
            }
        }
        Some(bits)
    }

    pub(super) fn mask(&self, cache: Option<&LayerCache>) -> Arc<Mask> {
        if let Some(cache) = cache
            && let Some(proof) = self.proof()
        {
            return cache.glyph_mask(proof, || self.draw());
        }
        Arc::new(self.draw())
    }
}

/// A character plane is painted in local space. Its independent 3D transform is applied
/// later, so motion alone preserves both the pixels and the GPU upload identity.
pub(super) fn plane_proof(geom: &TextGeom, g: &PlacedGlyph, matrix: Mat3, size: [u32; 2], offset: [f64; 2], scale: f64) -> Option<Vec<u64>> {
    if u64::from(size[0]) * u64::from(size[1]) > 1 << 19 {
        return None;
    }
    let raster = Raster { paths: std::slice::from_ref(&g.local), matrix, size, bold: g.bold, stroke: Some((g.stroke_width, g.join)) };
    let mut bits = raster.proof()?;
    bits.extend(offset.map(f64::to_bits));
    bits.extend([scale.to_bits(), u64::from(geom.fill_stroke), u64::from(geom.doc.stroke_over_fill), u64::from(g.apply_fill), g.xf.opacity.to_bits()]);
    bits.extend(g.xf.blur.map(f64::to_bits));
    bits.extend(g.fill.into_iter().chain(g.stroke).map(|v| u64::from(v.to_bits())));
    Some(bits)
}

#[cfg(test)]
mod tests {
    use effectcraft_geom::vec2;
    use kurbo::Shape;

    use super::*;

    #[test]
    fn retained_fill_repaints_exact_samples_and_separates_winding_rules() {
        use effectcraft_color::BlendMode;
        use effectcraft_path::FillRule;
        use effectcraft_raster::Image;

        let cache = LayerCache::new(1 << 20);
        let paths = [kurbo::Circle::new((43.75, 48.5), 40.25).to_path(0.1), kurbo::Circle::new((43.75, 48.5), 15.25).to_path(0.1)];
        let fill = |rule| Fill::new(&paths, Mat3::IDENTITY, [96, 100], rule, Some(&cache), Kind::Shape);
        let first = fill(FillRule::NonZero);
        let hole = fill(FillRule::EvenOdd);
        assert_ne!(first.samples, hole.samples);
        let mask = effectcraft_path::fill_coverage(&paths, &Mat3::IDENTITY, 96, 100, FillRule::NonZero);
        let mut actual = Image::new(105, 108);
        actual.data.fill([0.2, 0.3, 0.1, 0.5]);
        let mut expected = actual.clone();
        for col in [[1.125, -0.25, 0.875, 0.731], [0.02, 1.5, 0.4, 0.91]] {
            let again = fill(FillRule::NonZero);
            assert!(Arc::ptr_eq(&first.samples, &again.samples));
            again.paint::<false>(&mut actual, [4, 6], |c| {
                let a = c * (col[3] * 0.625);
                [col[0] * a, col[1] * a, col[2] * a, a]
            });
            super::super::paint_pass(&mut expected, [4, 6], BlendMode::Normal, &mask, col, 62.5, [0.0; 2]);
            assert_eq!(actual.data, expected.data);
        }
    }

    #[test]
    fn reuse_needs_the_same_phase_outline_clip_and_stroke_geometry() {
        let cache = LayerCache::new(1 << 20);
        let square = kurbo::Rect::new(3.25, 4.0, 15.5, 18.0).to_path(0.1);
        let other = kurbo::Rect::new(3.25, 4.0, 15.25, 18.0).to_path(0.1);
        let base = Raster { paths: std::slice::from_ref(&square), matrix: Mat3::IDENTITY, size: [21, 23], bold: 0.0, stroke: None };
        let stroke = Raster { stroke: Some((2.0, Join::Round)), ..base };
        let first = base.mask(Some(&cache));
        let ring = stroke.mask(Some(&cache));
        assert!(!Arc::ptr_eq(&first, &ring));
        for changed in [
            Raster { matrix: Mat3::translate(vec2(0.125, 0.0)), ..base },
            Raster { paths: std::slice::from_ref(&other), ..base },
            Raster { size: [17, 23], ..base },
            Raster { bold: 0.75, ..base },
            Raster { stroke: Some((2.0, Join::Bevel)), ..base },
            Raster { stroke: Some((3.0, Join::Round)), ..base },
            Raster { bold: 1.25, ..stroke },
        ] {
            let mask = changed.mask(Some(&cache));
            assert!(!Arc::ptr_eq(&mask, &first) && !Arc::ptr_eq(&mask, &ring));
            assert_eq!(mask.data, changed.draw().data);
        }
        assert!(Arc::ptr_eq(&first, &base.mask(Some(&cache))));
        assert!(Arc::ptr_eq(&ring, &stroke.mask(Some(&cache))));
    }
}
