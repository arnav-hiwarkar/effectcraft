//! One page of unfiltered coverage for a 2D text layer. Coordinates are half-open
//! buffer pixels. Atlas locations are frame-local, never part of pixel identity.

use std::collections::HashMap;
use std::sync::Arc;

use kurbo::Rect;

use super::{BlendMode, Mask, Mat3, PassTarget, TextGeom, visit_passes};
use crate::LayerCache;

pub struct Slot {
    /// Exact raster proof. Compare this as well as the location before skipping an upload.
    pub key: Arc<[u64]>,
    pub origin: [u32; 2],
    pub mask: Arc<Mask>,
}

pub struct Draw {
    pub slot: usize,
    pub bounds: Rect,
    pub color: [f32; 4],
    pub opacity: f64,
}

pub struct Plan {
    size: [u32; 2],
    blend: BlendMode,
    slots: Vec<Slot>,
    draws: Vec<Draw>,
}

impl Plan {
    /// Use the normal renderer on None (blur, uncacheable geometry or page overflow).
    /// The page size bounds retained mask pixels. Joined fills remain one coverage patch.
    pub fn build(geom: &TextGeom, size: [u32; 2], to_px: &Mat3, scale: f64, page: [u32; 2], cache: &LayerCache) -> Option<Self> {
        let mut plan = Self { size, blend: geom.blend, slots: Vec::new(), draws: Vec::new() };
        let mut indices = HashMap::<Arc<[u64]>, usize>::new();
        let (mut x, mut y, mut row) = (0, 0, 0);
        let mut add = |raster: super::coverage::Raster<'_>, at: [i64; 2], color, opacity, blur| {
            if blur != [0.0; 2] {
                return false;
            }
            let Some(proof) = raster.proof() else { return false };
            let [w, h] = raster.size;
            let slot = if let Some(&index) = indices.get(proof.as_slice()) {
                index
            } else {
                if w > page[0] - x {
                    x = 0;
                    y += row;
                    row = 0;
                }
                if w > page[0] || h > page[1] - y {
                    return false;
                }
                let index = plan.slots.len();
                let key: Arc<[u64]> = Arc::from(proof.as_slice());
                indices.insert(key.clone(), index);
                plan.slots.push(Slot { key, origin: [x, y], mask: cache.glyph_mask(proof, || raster.draw()) });
                x += w;
                row = row.max(h);
                index
            };
            let [left, top] = at.map(|v| v as f64);
            let bounds = Rect::new(left, top, left + f64::from(w), top + f64::from(h));
            plan.draws.push(Draw { slot, bounds, color, opacity });
            true
        };
        visit_passes(geom, size, to_px, scale, None, PassTarget::Atlas(&mut add)).then_some(plan)
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn blend(&self) -> BlendMode {
        self.blend
    }

    /// Clear the dirty rectangle and replay these passes in order, scissored to it.
    /// This includes unchanged ink overlapping a changed or removed pass.
    pub fn draws_in(&self, dirty: Rect) -> impl Iterator<Item = &Draw> {
        self.draws.iter().filter(move |draw| !draw.bounds.intersect(dirty).is_zero_area())
    }

    /// Compare in paint order, including both footprints of moves. A new buffer
    /// needs a full clear. Placement of the buffer in the comp is handled upstream.
    pub fn dirty(&self, previous: Option<&Self>) -> Option<Rect> {
        let Some(old) = previous.filter(|p| p.size == self.size && p.blend == self.blend) else {
            return Some(Rect::new(0., 0., self.size[0].into(), self.size[1].into()));
        };
        let mut dirty: Option<Rect> = None;
        for i in 0..self.draws.len().max(old.draws.len()) {
            let pair = [self.draws.get(i), old.draws.get(i)];
            if let [Some(a), Some(b)] = pair
                && a.bounds == b.bounds
                && a.color.map(f32::to_bits) == b.color.map(f32::to_bits)
                && a.opacity.to_bits() == b.opacity.to_bits()
                && self.slots[a.slot].key == old.slots[b.slot].key
            {
                continue;
            }
            for draw in pair.into_iter().flatten() {
                dirty = Some(dirty.map_or(draw.bounds, |r| r.union(draw.bounds)));
            }
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use kurbo::Shape;

    use super::*;
    use crate::text::{CharXf, Image, Mat4, PlacedGlyph, TextDoc, draw_glyphs, paint_pass, vec3};

    fn layer(xs: &[f64]) -> TextGeom {
        let glyphs = xs
            .iter()
            .map(|&x| PlacedGlyph {
                local: Rect::new(0.25, 4., 7.5, 14.).to_path(0.1),
                m: Mat4::translate(vec3(x, 0., 0.)),
                xf: CharXf::default(),
                fill: [1., 0., 0., 0.6],
                stroke: [0.; 4],
                stroke_width: 0.,
                join: effectcraft_path::Join::Miter,
                bold: 0.,
                apply_fill: true,
                char_index: 0,
                rest: [0.; 2],
            })
            .collect();
        TextGeom { doc: TextDoc::default(), glyphs, fill_stroke: 0, blend: BlendMode::Normal }
    }

    #[test]
    fn phase_and_clip_split_slots_but_integer_moves_and_tint_share() {
        let cache = LayerCache::new(1 << 20);
        let build = |g: &TextGeom, page| Plan::build(g, [100, 24], &Mat3::IDENTITY, 1., page, &cache);
        let mut geom = layer(&[5., 20., 40.25, 96., 120.]);
        geom.glyphs[1].fill[1] = 1.;
        let plan = build(&geom, [16, 64]).unwrap();
        assert_eq!(plan.draws.len(), 4);
        assert_eq!(plan.slots().len(), 3);
        assert_eq!(plan.draws[0].slot, plan.draws[1].slot);
        for pair in plan.slots().windows(2) {
            assert!(pair[0].origin[1] + pair[0].mask.height <= pair[1].origin[1]);
        }
        assert!(build(&geom, [16, 20]).is_none());
        geom.glyphs[1].xf.blur = [3., 0.];
        assert!(build(&geom, [128, 128]).is_none());
    }

    #[test]
    fn equal_bounds_still_invalidate_on_subpixel_motion_or_reordering() {
        let cache = LayerCache::new(1 << 20);
        let build = |g: &TextGeom| Plan::build(g, [100, 24], &Mat3::IDENTITY, 1., [64, 64], &cache).unwrap();
        let mut geom = layer(&[5., 5.25]);
        let first = build(&geom);
        let bounds = first.draws[0].bounds;
        assert_eq!(bounds, first.draws[1].bounds);
        assert!(build(&geom).dirty(Some(&first)).is_none());
        geom.glyphs.swap(0, 1);
        assert_eq!(build(&geom).dirty(Some(&first)), Some(bounds));
    }

    #[test]
    fn incremental_replay_matches_full_paint_after_edits() {
        let cache = LayerCache::new(1 << 20);
        let mut previous = None;
        let mut image = Image::new(100, 24);
        let mut tinted = layer(&[5., 70., 10.]);
        tinted.glyphs[2].fill = [0., 1., 0., 0.7];
        for geom in [layer(&[5., 70., 10.]), tinted, layer(&[5., 70., 30.]), layer(&[5., 70.]), layer(&[])] {
            let plan = Plan::build(&geom, [100, 24], &Mat3::IDENTITY, 1., [128, 128], &cache).unwrap();
            assert!(plan.dirty(Some(&plan)).is_none());
            let dirty = plan.dirty(previous.as_ref()).unwrap();
            let mut patch = Image::new(100, 24);
            let mut count = 0;
            for draw in plan.draws_in(dirty) {
                count += 1;
                let at = [draw.bounds.x0 as i64, draw.bounds.y0 as i64];
                paint_pass(&mut patch, at, plan.blend(), &plan.slots()[draw.slot].mask, draw.color, draw.opacity, [0.; 2]);
            }
            if previous.is_some() && !geom.glyphs.is_empty() {
                assert!(count < geom.glyphs.len(), "distant unchanged ink should be culled");
            }
            for y in dirty.y0 as usize..dirty.y1 as usize {
                let range = y * 100 + dirty.x0 as usize..y * 100 + dirty.x1 as usize;
                image.data[range.clone()].copy_from_slice(&patch.data[range]);
            }
            let mut reference = Image::new(100, 24);
            draw_glyphs(&geom, &mut reference, &Mat3::IDENTITY, 1., None, None);
            assert!(image.data == reference.data);
            previous = Some(plan);
        }
    }
}
