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

    /// A single whole-pixel translation must cover even the padding added for
    /// chroma. Otherwise a copied source pixel would replace a sampled edge.
    pub(crate) fn covering_pixel(&self, ctx: &EvalCtx, layer: &Layer, grid: crate::SolidGrid, rect: PxRect) -> Option<[f32; 4]> {
        let placement = self.solid_grid_placement(ctx, layer, grid);
        let [m] = placement.matrices.as_slice() else { return None };
        let spans = |at: f64, length: u32, lo: u32, hi: u32| at <= f64::from(lo) && at + f64::from(length) >= f64::from(hi);
        (m.is_affine()
            && whole_pixel_shift(m)
            && spans(m.0[0][2], grid.width, rect.x0, rect.x1)
            && spans(m.0[1][2], grid.height, rect.y0, rect.y1)
            && grid.pixel.iter().all(|v| v.is_finite()))
        .then_some(grid.pixel)
    }

    /// Normal placement over transparent black applies opacity to all
    /// four channels before the matte takes alpha or computes luminance.
    /// Require the same quantized source as a materialized layer buffer.
    pub(crate) fn uniform_matte_pixel(&self, ctx: &EvalCtx, matte: &Layer, area: PxRect) -> Option<[f32; 4]> {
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
            || matte.props.any_animated()
        {
            return None;
        }
        let opacity = ctx.opacity(matte) as f32;
        if !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let pixel = self.covering_pixel(ctx, matte, self.solid_grid(matte)?, area)?;
        Some(pixel.map(|v| v * opacity))
    }
}
