//! The support of a positive matte is an upper bound on where a finite
//! source can blend. Inversion and stencils invalidate that argument.
//! Keep this separate from drawn-rectangle keys, which omit shutter paths.
use effectcraft_color::BlendMode;
use effectcraft_project::{Layer, LayerSource, MatteKind, Quality};

use crate::color::PxRect;
use crate::layers::{join_rect, placement_rect};
use crate::{EvalCtx, Placement, Renderer, cache};

const EMPTY: PxRect = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };

struct Landing {
    rect: PxRect,
    placement: Placement,
    opacity: f32,
}

impl Landing {
    fn same(&self, other: &Self) -> bool {
        let (a, b) = (&self.placement.matrices, &other.placement.matrices);
        self.opacity.to_bits() == other.opacity.to_bits()
            && a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| {
                a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(x, y)| x.to_bits() == y.to_bits())
            })
    }
}

impl Renderer<'_> {
    fn plain_input(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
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

    fn positive_pair<'a>(&self, ctx: &EvalCtx<'a>, layer: &Layer) -> Option<(&'a Layer, MatteKind)> {
        let (matte, kind) = self.track_matte(ctx, layer)?;
        if !matches!(kind, MatteKind::Alpha | MatteKind::Luma)
            || !matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
            || matte.track_matte.is_some()
            || self.pipe.levels.is_none()
            || self.pipe.to_blend().is_some()
            || self.opacity_mul() != 1.0
            || self.active_accel().is_some()
            || !self.plain_input(ctx, layer)
            || !self.plain_input(ctx, matte)
        {
            return None;
        }
        Some((matte, kind))
    }

    // Use the very same scaled source extent and ordered placements as the
    // warp. A second evaluation of an expression is not a proof of equality.
    fn solid_landing(&self, ctx: &EvalCtx, layer: &Layer, (w, h): (u32, u32)) -> Option<Landing> {
        let grid = self.solid_grid(layer)?;
        let opacity = ctx.opacity(layer) as f32;
        if !grid.pixel.iter().all(|v| v.is_finite()) || !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let placement = self.plain_solid_placement(ctx, layer)?;
        if !placement.matrices.iter().all(|m| m.is_affine() && m.0.iter().flatten().all(|v| v.is_finite())) {
            return None;
        }
        let rect = placement_rect(&placement, (grid.width, grid.height), w, h);
        Some(Landing { rect, placement, opacity })
    }

    /// The matte can be active even with its video switch off. It can
    /// also have its own motion blur, which a center-time key cannot see.
    pub(super) fn matte_damage(&self, then: &EvalCtx, now: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Option<PxRect> {
        let (matte, _) = self.positive_pair(now, layer)?;
        let evaluate = |ctx: &EvalCtx| {
            if !matte.is_active_at(ctx.time) || !layer.is_active_at(ctx.time) {
                return Some(None);
            }
            Some(Some((self.solid_landing(ctx, layer, size)?, self.solid_landing(ctx, matte, size)?)))
        };
        let old = evaluate(then)?;
        let new = evaluate(now)?;
        if let (Some((a, b)), Some((c, d))) = (&old, &new)
            && a.same(c)
            && b.same(d)
        {
            return Some(EMPTY);
        }
        let support = |(a, b): (Landing, Landing)| a.rect.intersect(b.rect);
        Some(join_rect(old.map_or(EMPTY, support), new.map_or(EMPTY, support)))
    }
}
