//! The support of a positive matte is an upper bound on where a finite
//! source can blend. Inversion and stencils invalidate that argument.
//! Keep this separate from drawn-rectangle keys, which omit shutter paths.
use effectcraft_color::BlendMode;
use effectcraft_project::{ItemId, Layer, LayerSource, MatteKind, Quality};
use effectcraft_time::Tick;

use crate::color::PxRect;
use crate::layers::{apply_matte_pixel, join_rect, placement_rect, whole_pixel_shift};
use crate::{EvalCtx, Image, Placement, Renderer, cache};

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
            if !layer.is_active_at(ctx.time) {
                return Some(None);
            }
            let fill = self.solid_landing(ctx, layer, size)?;
            if !matte.is_active_at(ctx.time) {
                return Some(None);
            }
            Some(Some((fill, self.solid_landing(ctx, matte, size)?)))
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

    /// A single whole-pixel translation must cover even the padding added for
    /// chroma. Otherwise a copied source pixel would replace a sampled edge.
    fn covering_pixel(&self, ctx: &EvalCtx, layer: &Layer, rect: PxRect) -> Option<[f32; 4]> {
        let grid = self.solid_grid(layer)?;
        let placement = self.plain_solid_placement(ctx, layer)?;
        let [m] = placement.matrices.as_slice() else { return None };
        let spans = |at: f64, length: u32, lo: u32, hi: u32| at <= f64::from(lo) && at + f64::from(length) >= f64::from(hi);
        (m.is_affine()
            && whole_pixel_shift(m)
            && spans(m.0[0][2], grid.width, rect.x0, rect.x1)
            && spans(m.0[1][2], grid.height, rect.y0, rect.y1)
            && grid.pixel.iter().all(|v| v.is_finite()))
        .then_some(grid.pixel)
    }

    /// Avoid expanding the canvas or generating an entire fill for a small
    /// patch. The provider still uses canvas-space warping, including the
    /// full shutter. Only the final coordinate-independent blend moves.
    pub(crate) fn solid_matte_tile(&self, id: ItemId, t: Tick, rect: PxRect) -> Option<Image> {
        let comp = self.project.comp(id)?;
        if !(2..=3).contains(&comp.layers.len())
            || !comp.layers.iter().any(|l| l.track_matte.is_some())
            || self.clip.is_some()
            || self.part.is_some()
            || self.profile.is_some()
            || self.pipe.space.is_some()
            || !self.output_as_drawn()
            || comp.layers.iter().enumerate().any(|(i, l)| comp.layers.iter().take(i).any(|other| other.id == l.id))
        {
            return None;
        }
        let size = crate::frame_size(comp.width, comp.height, self.opts.scale);
        let pixels = u128::from(super::area(rect));
        if !rect.within(size.0, size.1) || pixels == 0 || pixels * 4 >= u128::from(size.0) * u128::from(size.1) * 3 {
            return None;
        }
        let ctx = self.ctx(id, comp, t);
        let visible = self.visible_layers(&ctx);
        let (layer, base) = match visible.as_slice() {
            [fill] => (*fill, None),
            [back, fill] => (*fill, Some(*back)),
            _ => return None,
        };
        let (matte, kind) = self.positive_pair(&ctx, layer)?;
        let fill = self.covering_pixel(&ctx, layer, rect)?;
        let opacity = self.layer_opacity(&ctx, layer);
        if !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let background = if let Some(back) = base {
            if back.track_matte.is_some() || back.blend_mode != BlendMode::Normal || !self.plain_input(&ctx, back) || self.layer_opacity(&ctx, back) != 1.0 {
                return None;
            }
            self.covering_pixel(&ctx, back, rect)?
        } else {
            [0.0; 4]
        };
        let mut tile = Image::filled(rect.x1 - rect.x0, rect.y1 - rect.y0, background);
        if opacity == 0.0 || !matte.is_active_at(t) {
            return Some(tile);
        }
        let mo = ctx.opacity(matte) as f32;
        if !(0.0..=1.0).contains(&mo) || !self.solid_grid(matte)?.pixel.iter().all(|v| v.is_finite()) {
            return None;
        }
        if mo == 0.0 {
            return Some(tile);
        }
        let buf = self.layer_buf(&ctx, matte)?;
        let pl = self.placement(&ctx, matte, &buf);
        let clipped = Renderer { clip: Some(rect), ..*self };
        let (mut mask, x, y) = clipped.isolated_crop(size, &pl, &buf, mo)?;
        if mask.is_empty() {
            return Some(tile);
        }
        let (dx, dy) = (x.checked_sub(rect.x0)?, y.checked_sub(rect.y0)?);
        if dx.checked_add(mask.width)? > tile.width || dy.checked_add(mask.height)? > tile.height {
            return None;
        }
        for q in &mut mask.data {
            let mut p = fill;
            apply_matte_pixel(&mut p, *q, kind);
            *q = p;
        }
        tile.blend_from_at(&mask, dx, dy, layer.blend_mode, opacity, layer.id.0 as u32);
        self.pipe.quantize(&mut tile);
        Some(tile)
    }
}
