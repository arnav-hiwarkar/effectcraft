//! The rectangle actually delivered after an in-bounds crop and codec fit.
//! Placement remains in canvas coordinates. Damage, tiles, dither and 4:2:0
//! cells in a retained picture are relative to its own top-left pixel.

use super::{Comp, Cx, PxRect};

#[derive(Clone, Copy)]
pub(crate) struct Aperture {
    pub(super) source: PxRect,
}

impl Cx<'_> {
    pub(crate) fn aperture(&self, comp: &Comp) -> Option<Aperture> {
        let output = self.job.output;
        if output.resize.enabled || (output.crop.enabled && !self.clip_crop) {
            return None;
        }
        let settings = self.job.settings;
        let (w, h) = settings.output_size(comp);
        let (t, l, b, r) = output.crop.edges(w, h, settings.effective_scale(comp));
        let (x0, y0) = (u32::try_from(l).ok()?, u32::try_from(t).ok()?);
        let right = w.checked_sub(u32::try_from(r).ok()?)?;
        let bottom = h.checked_sub(u32::try_from(b).ok()?)?;
        let (width, height) = output.output_size(comp, settings);
        let (x1, y1) = (x0.checked_add(width)?, y0.checked_add(height)?);
        // H.264/HEVC may remove the last column or row. Padding, including
        // a one-pixel dimension enlarged to two, has different semantics.
        if width == 0 || height == 0 || x1 > right || y1 > bottom || (!output.crop.enabled && (width, height) != (w, h)) {
            return None;
        }
        Some(Aperture { source: PxRect { x0, y0, x1, y1 } })
    }
}

impl Aperture {
    pub(crate) fn size(self) -> (u32, u32) {
        (self.source.x1 - self.source.x0, self.source.y1 - self.source.y0)
    }

    /// The intersection in both canvas and picture coordinates.
    pub(crate) fn intersect(self, r: PxRect) -> Option<(PxRect, PxRect)> {
        let s = self.source;
        let (x0, y0) = (r.x0.max(s.x0), r.y0.max(s.y0));
        let (x1, y1) = (r.x1.min(s.x1), r.y1.min(s.y1));
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        let local = PxRect { x0: x0 - s.x0, y0: y0 - s.y0, x1: x1 - s.x0, y1: y1 - s.y0 };
        Some((PxRect { x0, y0, x1, y1 }, local))
    }
}
