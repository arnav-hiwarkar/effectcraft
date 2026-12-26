//! An opaque generated solid, translated by whole pixels, is constant
//! throughout any rectangle it covers. Never assume its exterior is opaque.
use effectcraft_project::{Layer, LayerSource, Quality};

use super::whole_pixel_shift;
use crate::color::PxRect;
use crate::{EvalCtx, Renderer, cache};

impl Renderer<'_> {
    pub(crate) fn plain_matte_solid(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        let LayerSource::Solid { item } = layer.source else { return false };
        self.project.item(item).is_some_and(|i| i.proxy.is_none())
            && self.independent_2d(ctx, layer)
            && !layer.switches.collapse
            && !layer.switches.adjustment
            && !layer.preserve_transparency
            && self.quality(layer) == Quality::Best
            && layer.layer_styles().is_none()
            && layer.masks().is_some_and(|g| g.children.is_empty())
            && layer.effects().is_some_and(|g| g.children.is_empty())
            && !cache::has_expression(&layer.props)
    }

    /// Only the single-pose integer copy has a sharp half-open edge. Compute
    /// both edges before saturating to canvas coordinates for negative shifts.
    pub(crate) fn solid_span(placement: &crate::Placement, grid: crate::SolidGrid, rect: PxRect) -> Option<PxRect> {
        let [m] = placement.matrices.as_slice() else { return None };
        if m.0[2] != [0.0, 0.0, 1.0] || !whole_pixel_shift(m) || !grid.pixel.iter().all(|v| v.is_finite()) {
            return None;
        }
        let (x, y) = (m.0[0][2], m.0[1][2]);
        Some(rect.intersect(PxRect {
            x0: x as u32,
            y0: y as u32,
            x1: (x + f64::from(grid.width)) as u32,
            y1: (y + f64::from(grid.height)) as u32,
        }))
    }

    /// A copied foreground must cover even the padding added for chroma.
    pub(crate) fn covering_pixel(&self, ctx: &EvalCtx, layer: &Layer, grid: crate::SolidGrid, rect: PxRect) -> Option<[f32; 4]> {
        let at = self.solid_grid_placement(ctx, layer, grid);
        (Self::solid_span(&at, grid, rect)? == rect).then_some(grid.pixel)
    }

    /// Normal placement over transparent black applies opacity to all
    /// four channels before the matte takes alpha or computes luminance.
    /// Require the same quantized source as a materialized layer buffer.
    pub(crate) fn solid_matte_span(&self, ctx: &EvalCtx, matte: &Layer, area: PxRect) -> Option<(PxRect, [f32; 4])> {
        if self.profile.is_some()
            || self.depth != 0
            || self.pipe.levels.is_none()
            || self.pipe.space.is_some()
            || self.pipe.to_blend().is_some()
            || self.active_accel().is_some()
            || self.clip.is_some_and(|c| c.intersect(area) != area)
            || !matte.is_active_at(ctx.time)
            || matte.track_matte.is_some()
            || !self.plain_matte_solid(ctx, matte)
        {
            return None;
        }
        let opacity = ctx.opacity(matte) as f32;
        if !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let grid = self.solid_grid(matte)?;
        let at = self.solid_grid_placement(ctx, matte, grid);
        let span = Self::solid_span(&at, grid, area)?;
        Some((span, grid.pixel.map(|v| v * opacity)))
    }
}
