//! Canvas-space support for an isolated fill and its track matte. The
//! original matrices still determine every source tap, even on a clip.

use super::{
    BlendMode, Buf, Coverage, EvalCtx, Image, IndexedParallelIterator, IntoParallelRefIterator, Layer, MatteKind, ParallelIterator, Placement, PlacementBlend,
    Renderer, WarpOpts, WarpSource, apply_matte_pixel, color::PxRect, matte_bounds_safe,
};

pub(super) enum Isolation {
    Crop(Coverage),
    // Carry a provider evaluated during planning into the ordinary full
    // placement. Expressions and footage reads must run only once.
    Whole(Option<Image>),
}

impl Renderer<'_> {
    pub(super) fn isolate_pair(
        &self,
        ctx: &EvalCtx,
        matte: Option<(&Layer, MatteKind)>,
        size: (u32, u32),
        pl: &Placement,
        buf: &Buf,
    ) -> Isolation {
        let crop = self.isolated_crop(size, pl, buf, 1.0, None);
        let Some((m, kind)) = matte else {
            return crop.map_or(Isolation::Whole(None), Isolation::Crop);
        };
        let (mask, drawn) = self.mask_landing(ctx, m, size, crop.as_ref().map(Coverage::rect));
        let mut fill = if let Some(crop) = crop {
            crop
        } else if (mask.image.width, mask.image.height) == size {
            return Isolation::Whole(Some(mask.image));
        } else {
            // Outside a positive matte no finite fill can contribute.
            // Outside an inverted matte the entire fill survives.
            let limited = if matches!(kind, MatteKind::Alpha | MatteKind::Luma) && can_limit(pl, buf, 1.0) {
                self.isolated_crop(size, pl, buf, 1.0, Some(mask.rect()))
            } else {
                None
            };
            limited.unwrap_or_else(|| self.whole_landing(size, pl, buf, 1.0).0)
        };
        let r = fill.rect();
        let bounds = [r.x0.saturating_sub(mask.x), r.y0.saturating_sub(mask.y), r.x1.saturating_sub(mask.x), r.y1.saturating_sub(mask.y)];
        if !matte_bounds_safe(&mask.image, drawn, bounds) {
            // Zero times NaN can change pixels beyond the fill's landing.
            fill.image = fill.image.crop(-i64::from(fill.x), -i64::from(fill.y), size.0, size.1);
            (fill.x, fill.y) = (0, 0);
        }
        fill.multiply(&mask, kind);
        Isolation::Crop(fill)
    }

    fn mask_landing(&self, ctx: &EvalCtx, m: &Layer, size: (u32, u32), limit: Option<PxRect>) -> (Coverage, Option<[u32; 4]>) {
        if m.is_active_at(ctx.time)
            && let Some(buf) = self.layer_buf(ctx, m)
        {
            let opacity = ctx.opacity(m) as f32;
            let pl = self.placement(ctx, m, &buf);
            if let Some(mask) = self.isolated_crop(size, &pl, &buf, opacity, None) {
                return (mask, None);
            }
            if let Some(limit) = limit
                && can_limit(&pl, &buf, opacity)
                && let Some(mask) = self.isolated_crop(size, &pl, &buf, opacity, Some(limit))
            {
                return (mask, None);
            }
            return self.whole_landing(size, &pl, &buf, opacity);
        }
        (Coverage { image: Image::default(), x: 0, y: 0 }, None)
    }

    fn whole_landing(&self, size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32) -> (Coverage, Option<[u32; 4]>) {
        let mut image = Image::new(size.0, size.1);
        let drawn = self.place_changed(pl, buf, &mut image, PlacementBlend { mode: BlendMode::Normal, opacity, quantize: None });
        (Coverage { image, x: 0, y: 0 }, drawn)
    }

    fn isolated_crop(&self, size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, limit: Option<PxRect>) -> Option<Coverage> {
        let shutter = pl.matrices.len() != 1;
        // place_changed accumulates an unclipped shutter. Its support may
        // still be clipped by the other operand. A single warp also honors
        // the renderer's clip. Landing keeps the unclipped sampling origin.
        let clip = match (shutter, self.clip, limit) {
            (true, _, limit) | (false, None, limit) => limit,
            (false, Some(c), limit) => Some(limit.map_or(c, |r| r.intersect(c))),
        };
        let opts = WarpOpts { sampling: pl.sampling, opacity: if shutter { 1.0 } else { opacity }, clip: clip.map(PxRect::to_rect), ..Default::default() };
        let (mut image, x, y) = WarpSource::new(&buf.img).isolated(size, &pl.matrices, &opts)?;
        if shutter {
            let mut placed = Image::new(image.width, image.height);
            placed.blend_from(&image, BlendMode::Normal, opacity, 0);
            image = placed;
        }
        Some(Coverage { image, x, y })
    }
}

// A finite source alone need not stay finite through filtering. Leave
// headroom for mip sums, bicubic interpolation, shutter sums and Normal
// blending. Refuse extreme coordinates before skipping unobserved taps.
fn can_limit(pl: &Placement, buf: &Buf, opacity: f32) -> bool {
    (0.0..=1.0).contains(&opacity)
        && pl.matrices.iter().all(|m| m.is_affine() && m.inverse().is_some_and(|inv| inv.0.iter().flatten().all(|v| v.abs() <= 1.0e9)))
        && buf.img.data.par_iter().all(|p| p.iter().all(|v| v.abs() <= 65536.0))
}

impl Coverage {
    fn multiply(&mut self, mask: &Self, kind: MatteKind) {
        let (dx, dy) = (i64::from(self.x) - i64::from(mask.x), i64::from(self.y) - i64::from(mask.y));
        let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
        let region = if inverted { self.rect().intersect(mask.rect()) } else { self.rect() };
        if region.x0 >= region.x1 || region.y0 >= region.y1 {
            return;
        }
        let left = (region.x0 - self.x) as usize;
        let right = (region.x1 - self.x) as usize;
        let top = (region.y0 - self.y) as usize;
        let bottom = (region.y1 - self.y) as usize;
        self.image.rows_mut().skip(top).take(bottom - top).for_each(|(j, row)| {
            for (i, p) in row[left..right].iter_mut().enumerate() {
                apply_matte_pixel(p, mask.image.get((i + left) as i64 + dx, j as i64 + dy), kind);
            }
        });
    }
}
