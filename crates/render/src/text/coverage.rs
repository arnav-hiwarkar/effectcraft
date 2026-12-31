//! Cache the exact inputs to the rasterizer after clipping and run formation.
//! Integer movement can cancel out in the patch transform. Never round the phase.

use std::sync::Arc;

use effectcraft_geom::Mat3;
use effectcraft_path::{BezPath, Join, StrokeStyle};
use effectcraft_raster::Mask;
use kurbo::PathEl;

use super::{PlacedGlyph, TextGeom, grown_coverage};
use crate::LayerCache;
use crate::raster_census::{self, Kind};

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
