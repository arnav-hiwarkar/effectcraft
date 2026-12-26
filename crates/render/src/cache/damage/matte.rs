//! The support of a positive matte is an upper bound on where a finite
//! source can blend. Inversion and stencils invalidate that argument.
//! Keep this separate from drawn-rectangle keys, which omit shutter paths.
use effectcraft_color::BlendMode;
use effectcraft_project::{ItemId, Layer, MatteKind};
use effectcraft_time::Tick;

use crate::color::PxRect;
use crate::layers::{apply_matte_pixel, checked_grid_landing, join_rect};
use crate::{EvalCtx, Image, Placement, Renderer};

const EMPTY: PxRect = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };

/// If three visible boundaries coincide, the symmetric difference is
/// just one strip. Otherwise retain the ordinary union of both landings.
pub(super) fn moving_edge(a: PxRect, b: PxRect) -> Option<PxRect> {
    let strip = |lo: u32, hi: u32, other_lo: u32, other_hi: u32| {
        if lo == other_lo {
            Some((hi.min(other_hi), hi.max(other_hi)))
        } else if hi == other_hi {
            Some((lo.min(other_lo), lo.max(other_lo)))
        } else {
            None
        }
    };
    if (a.y0, a.y1) == (b.y0, b.y1) {
        let (x0, x1) = strip(a.x0, a.x1, b.x0, b.x1)?;
        Some(PxRect { x0, x1, ..a })
    } else if (a.x0, a.x1) == (b.x0, b.x1) {
        let (y0, y1) = strip(a.y0, a.y1, b.y0, b.y1)?;
        Some(PxRect { y0, y1, ..a })
    } else {
        None
    }
}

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
    fn solid_pair<'a>(&self, ctx: &EvalCtx<'a>, layer: &Layer) -> Option<(&'a Layer, MatteKind)> {
        let (matte, kind) = self.track_matte(ctx, layer)?;
        if !matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
            || matte.track_matte.is_some()
            || self.pipe.levels.is_none()
            || self.pipe.to_blend().is_some()
            || self.opacity_mul() != 1.0
            || self.active_accel().is_some()
            || !self.plain_matte_solid(ctx, layer)
            || !self.plain_matte_solid(ctx, matte)
        {
            return None;
        }
        Some((matte, kind))
    }

    /// Cold-crop admission is independent of the current frame. Check every
    /// layer, including inactive ones, before ignoring any off-window motion.
    pub fn can_clip_solid_matte(&self, id: ItemId) -> bool {
        let Some(comp) = self.project.comp(id) else { return false };
        if !(2..=3).contains(&comp.layers.len())
            || self.proxy_for(id).is_some()
            || self.opts.backend != crate::Backend::Cpu
            || self.clip.is_some()
            || self.part.is_some()
            || self.profile.is_some()
            || self.pipe.levels != Some(255.0)
            || self.pipe.space.is_some()
            || !self.output_as_drawn()
        {
            return false;
        }
        let ctx = self.ctx(id, comp, Tick::ZERO);
        let mut pairs = comp.layers.iter().filter(|l| l.track_matte.is_some());
        let Some(fill) = pairs.next() else { return false };
        pairs.next().is_none()
            && self.solid_pair(&ctx, fill).is_some()
            && comp.layers.iter().enumerate().all(|(i, l)| {
                self.plain_matte_solid(&ctx, l)
                    && self.bounded(l)
                    && self.solid_grid(l).is_some()
                    && !comp.layers.iter().take(i).any(|other| other.id == l.id)
            })
    }

    // Use the very same scaled source extent and ordered placements as the
    // warp. A second evaluation of an expression is not a proof of equality.
    fn solid_landing(&self, ctx: &EvalCtx, layer: &Layer, window: PxRect) -> Option<Landing> {
        let grid = self.solid_grid(layer)?;
        let opacity = ctx.opacity(layer) as f32;
        if !grid.pixel.iter().all(|v| v.is_finite()) || !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let placement = self.solid_grid_placement(ctx, layer, grid);
        if !placement.matrices.iter().all(|m| m.is_affine() && m.0.iter().flatten().all(|v| v.is_finite())) {
            return None;
        }
        let rect = checked_grid_landing(&placement, (grid.width, grid.height), window)?;
        Some(Landing { rect, placement, opacity })
    }

    /// The matte can be active even with its video switch off. It can
    /// also have its own motion blur, which a center-time key cannot see.
    pub(super) fn changing_fill_damage(&self, then: &EvalCtx, now: &EvalCtx, layer: &Layer, window: PxRect) -> Option<PxRect> {
        let (matte, kind) = self.solid_pair(now, layer)?;
        let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
        let evaluate = |ctx: &EvalCtx| {
            if !layer.is_active_at(ctx.time) {
                return Some(None);
            }
            let fill = self.solid_landing(ctx, layer, window)?;
            let mask = if matte.is_active_at(ctx.time) { Some(self.solid_landing(ctx, matte, window)?) } else { None };
            Some(Some((fill, mask)))
        };
        let old = evaluate(then)?;
        let new = evaluate(now)?;
        let same_mask = |a: &Option<Landing>, b: &Option<Landing>| match (a, b) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if let (Some((a, b)), Some((c, d))) = (&old, &new)
            && a.same(c)
            && same_mask(b, d)
        {
            return Some(EMPTY);
        }
        // An inverted provider can reveal the entire fill, including
        // when it is inactive. Never clip that fill to the provider.
        let support = |(fill, mask): (Landing, Option<Landing>)| {
            if inverted { fill.rect } else { mask.map_or(EMPTY, |m| fill.rect.intersect(m.rect)) }
        };
        Some(join_rect(old.map_or(EMPTY, support), new.map_or(EMPTY, support)))
    }

    /// Render a single solid foreground on transparent black. Avoid
    /// generating the plane when its pixel is uniform across the patch.
    /// A large nonaligned foreground stays on the ordinary canvas path.
    fn patch_foreground(&self, ctx: &EvalCtx, layer: &Layer, rect: PxRect, size: (u32, u32)) -> Option<(Image, u32, u32)> {
        let grid = self.solid_grid(layer)?;
        if u64::from(grid.width) * u64::from(grid.height) > u64::from(size.0) * u64::from(size.1) / 2 {
            let pixel = self.covering_pixel(ctx, layer, grid, rect)?;
            return Some((Image::filled(rect.x1 - rect.x0, rect.y1 - rect.y0, pixel), rect.x0, rect.y0));
        }
        let buf = self.layer_buf(ctx, layer)?;
        let pl = self.placement(ctx, layer, &buf);
        self.isolated_crop(size, &pl, &buf, 1.0, Some(rect))
    }

    /// Only a positive matte can discard the fill outside its own landing.
    /// In that case a uniform fill can reuse the provider's allocation.
    fn matted_patch(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        (matte, kind): (&Layer, MatteKind),
        rect: PxRect,
        size: (u32, u32),
    ) -> Option<(Image, u32, u32)> {
        let active = matte.is_active_at(ctx.time);
        let mo = if active { ctx.opacity(matte) as f32 } else { 0.0 };
        if !(0.0..=1.0).contains(&mo) || !self.solid_grid(matte)?.pixel.iter().all(|v| v.is_finite()) {
            return None;
        }
        let positive = matches!(kind, MatteKind::Alpha | MatteKind::Luma);
        if mo == 0.0 {
            return if positive { Some((Image::new(0, 0), 0, 0)) } else { self.patch_foreground(ctx, layer, rect, size) };
        }
        let grid = self.solid_grid(layer)?;
        if positive
            && grid.width >= rect.x1 - rect.x0
            && grid.height >= rect.y1 - rect.y0
            && let Some(fill) = self.covering_pixel(ctx, layer, grid, rect)
        {
            if let Some((span, q)) = self.solid_matte_span(ctx, matte, rect) {
                if span.x0 == span.x1 || span.y0 == span.y1 {
                    return Some((Image::new(0, 0), 0, 0));
                }
                let mut pixel = fill;
                apply_matte_pixel(&mut pixel, q, kind);
                return Some((Image::filled(span.x1 - span.x0, span.y1 - span.y0, pixel), span.x0, span.y0));
            }
            let buf = self.layer_buf(ctx, matte)?;
            let pl = self.placement(ctx, matte, &buf);
            let (mut mask, x, y) = self.isolated_crop(size, &pl, &buf, mo, Some(rect))?;
            for q in &mut mask.data {
                let mut p = fill;
                apply_matte_pixel(&mut p, *q, kind);
                *q = p;
            }
            return Some((mask, x, y));
        }
        let crop = self.patch_foreground(ctx, layer, rect, size)?;
        let clipped = Renderer { clip: Some(rect), ..*self };
        Some(clipped.mask_crop(ctx, (matte, kind), crop, size))
    }

    /// Avoid expanding the canvas or generating an entire fill for a small
    /// patch. The provider still uses canvas-space warping, including the
    /// full shutter. Only the final coordinate-independent blend moves.
    pub(crate) fn solid_matte_tile(&self, id: ItemId, t: Tick, rect: PxRect) -> Option<Image> {
        let comp = self.project.comp(id)?;
        if !(2..=3).contains(&comp.layers.len())
            || !comp.layers.iter().any(|l| l.track_matte.is_some())
            || self.proxy_for(id).is_some()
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
        let pair = self.solid_pair(&ctx, layer)?;
        let opacity = self.layer_opacity(&ctx, layer);
        if !(0.0..=1.0).contains(&opacity) {
            return None;
        }
        let background = if let Some(back) = base {
            if back.track_matte.is_some() || back.blend_mode != BlendMode::Normal || !self.plain_matte_solid(&ctx, back) || self.layer_opacity(&ctx, back) != 1.0 {
                return None;
            }
            self.covering_pixel(&ctx, back, self.solid_grid(back)?, rect)?
        } else {
            [0.0; 4]
        };
        let (w, h) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        if opacity == 0.0 {
            return Some(Image::filled(w, h, background));
        }
        let (src, x, y) = self.matted_patch(&ctx, layer, pair, rect, size)?;
        if src.is_empty() {
            return Some(Image::filled(w, h, background));
        }
        let (dx, dy) = (x.checked_sub(rect.x0)?, y.checked_sub(rect.y0)?);
        if dx.checked_add(src.width)? > w || dy.checked_add(src.height)? > h {
            return None;
        }
        let mut tile = Image::filled(w, h, background);
        tile.blend_from_at(&src, dx, dy, layer.blend_mode, opacity, layer.id.0 as u32);
        self.pipe.quantize(&mut tile);
        Some(tile)
    }
}
