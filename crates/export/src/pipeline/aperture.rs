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

impl Aperture {
    /// The renderer bounds both poses on the original canvas. Expand to
    /// chroma cells after translation, since the crop can change phase.
    pub(super) fn damage(self, damage: super::Damage) -> super::Damage {
        use super::Damage;

        let Damage::Rect(rect) = damage else { return damage };
        let Some((_, local)) = self.intersect(rect) else { return Damage::Nothing };
        let (w, h) = self.size();
        let rect = PxRect {
            x0: local.x0 & !1,
            y0: local.y0 & !1,
            x1: local.x1.next_multiple_of(2).min(w),
            y1: local.y1.next_multiple_of(2).min(h),
        };
        let area = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
        // Dense damage costs a clone of the old picture as well as the draw.
        if area * 4 >= u64::from(w) * u64::from(h) * 3 { Damage::Whole } else { Damage::Rect(rect) }
    }

    /// Map an aligned output patch back for sampling, without changing its extent.
    pub(super) fn canvas(self, local: PxRect) -> PxRect {
        let (x, y) = (self.source.x0, self.source.y0);
        PxRect { x0: x + local.x0, y0: y + local.y0, x1: x + local.x1, y1: y + local.y1 }
    }
}

/// For packers that cannot accept an RGBA8 patch, prove only equality.
/// A single changed pixel sends the requested picture to its usual renderer.
/// Compare before resize or padding, so no resampling kernel is truncated.
pub(super) struct CropComparison<'a> {
    renderer: super::Renderer<'a>,
    comp: effectcraft_project::ItemId,
    source: PxRect,
}

impl Cx<'_> {
    pub(super) fn crop_comparison(&self, comp: &Comp) -> Option<CropComparison<'_>> {
        if !self.clip_crop
            || self.frame_times.is_some()
            || self.choice()?.renderer != crate::JobRenderer::Cpu
            || !std::ptr::eq(comp, self.comp()?)
            || !self.can_hold()
        {
            return None;
        }
        let renderer = self.renderer_on(crate::JobRenderer::Cpu);
        let window = self.clip_output(&mut self.renderer_on(crate::JobRenderer::Cpu))?;
        Some(CropComparison { renderer, comp: self.job.comp, source: window.source })
    }
}

impl CropComparison<'_> {
    pub(super) fn same(&self, a: super::FrameSample, b: super::FrameSample, rects: &super::DrawnRects) -> bool {
        use super::FrameSample::{Fields, Progressive};

        let same = |s, t| s == t || self.renderer.crop_damage(self.comp, s, t, rects, self.source) == super::Damage::Nothing;
        match (a, b) {
            (Progressive(s), Progressive(t)) => same(s, t),
            (Fields { first: a, second: b, upper_first: u }, Fields { first: c, second: d, upper_first: v }) => u == v && same(a, c) && same(b, d),
            _ => false,
        }
    }
}
