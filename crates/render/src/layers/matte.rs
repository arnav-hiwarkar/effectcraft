//! Canvas-space support for an isolated fill and its track matte. The
//! original matrices still determine every source tap, even on a clip.

use rayon::slice::ParallelSlice;

use super::{
    BlendMode, Buf, Coverage, EvalCtx, Image, IndexedParallelIterator, IntoParallelRefIterator, Layer, MatteKind, ParallelIterator, Placement, PlacementBlend,
    Renderer, WarpOpts, WarpSource, apply_matte_pixel, color::PxRect, matte_bounds_safe, matte_factor,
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
        let (mask, mut drawn) = self.mask_landing(ctx, m, size, crop.as_ref().map(Coverage::rect));
        let mut fill = if let Some(crop) = crop {
            crop
        } else if (mask.image.width, mask.image.height) == size {
            // Only a complete provider includes the exterior needed to
            // compute support *after* inversion. Even a full landing can
            // reveal a tiny punched hole or a title over opaque black.
            let Some(r) = support(&mask.image, kind) else { return Isolation::Whole(Some(mask.image)) };
            if !can_limit(pl, buf, 1.0) {
                return Isolation::Whole(Some(mask.image));
            }
            let Some(crop) = self.isolated_crop(size, pl, buf, 1.0, Some(r)) else { return Isolation::Whole(Some(mask.image)) };
            drawn = Some([r.x0, r.y0, r.x1, r.y1]);
            crop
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
        fill.masked_by(&mask, kind, drawn, size);
        Isolation::Crop(fill)
    }

    /// A special Advanced 3D layer has already taken its opacity and
    /// occlusion. Its provider can be another camera window or a 2D warp.
    pub(crate) fn composite_projected(&self, ctx: &EvalCtx, layer: &Layer, mut fill: Coverage, canvas: &mut Image, projected: Option<Coverage>) {
        let size = (canvas.width, canvas.height);
        let whole = layer.blend_mode.is_stencil()
            || (layer.preserve_transparency && (fill.image.width, fill.image.height) != size && !canvas.data.par_iter().all(|p| p[3].is_finite()));
        if whole {
            fill.expand(size);
        }
        if let Some((m, kind)) = self.track_matte(ctx, layer) {
            let (mask, drawn) = match projected {
                Some(mask) => (mask, None),
                None => self.mask_landing(ctx, m, size, Some(fill.rect())),
            };
            fill.masked_by(&mask, kind, drawn, size);
        }
        self.blend_matted_crop(layer, fill, canvas, 1.0);
    }

    fn mask_landing(&self, ctx: &EvalCtx, m: &Layer, size: (u32, u32), limit: Option<PxRect>) -> (Coverage, Option<[u32; 4]>) {
        if m.is_active_at(ctx.time)
            && let Some(buf) = self.layer_buf(ctx, m)
        {
            let opacity = ctx.opacity(m) as f32;
            let pl = self.placement(ctx, m, &buf);
            if pl.matrices.len() == 1 && opacity <= 0.0 {
                return (Coverage { image: Image::default(), x: 0, y: 0 }, None);
            }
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

/// Exact support of a canvas-sized mask in its final space. Never use
/// alpha bounds for luma, nor a visibility threshold for faint edges.
/// A NaN factor participates even where the foreground is transparent.
fn support(mask: &Image, kind: MatteKind) -> Option<PxRect> {
    let contributes = |p: &[f32; 4]| matte_factor(*p, kind) != 0.0;
    if contributes(mask.data.first()?) && contributes(mask.data.last()?) {
        return None;
    }
    let [x0, y0, x1, y1] = mask
        .data
        .par_chunks(mask.width.max(1) as usize)
        .enumerate()
        .filter_map(|(y, row)| Some([row.iter().position(contributes)? as u32, y as u32, row.iter().rposition(contributes)? as u32 + 1, y as u32 + 1]))
        .reduce_with(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
        .unwrap_or([0; 4]);
    let area = mask.data.len();
    ((x1 - x0) as usize * (y1 - y0) as usize <= area - area / 4).then_some(PxRect { x0, y0, x1, y1 })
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
    pub(crate) fn at(image: Image, x: u32, y: u32) -> Self {
        Self { image, x, y }
    }

    fn expand(&mut self, size: (u32, u32)) {
        if (self.image.width, self.image.height) != size {
            self.image = self.image.crop(-i64::from(self.x), -i64::from(self.y), size.0, size.1);
            (self.x, self.y) = (0, 0);
        }
    }

    fn masked_by(&mut self, mask: &Self, kind: MatteKind, drawn: Option<[u32; 4]>, size: (u32, u32)) {
        let r = self.rect();
        let bounds = [r.x0.saturating_sub(mask.x), r.y0.saturating_sub(mask.y), r.x1.saturating_sub(mask.x), r.y1.saturating_sub(mask.y)];
        if !matte_bounds_safe(&mask.image, drawn, bounds) {
            // Zero times NaN can change pixels beyond the fill's landing.
            self.expand(size);
        }
        self.multiply(mask, kind);
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luma_support_counts_faint_and_nonfinite_color_independently_of_alpha() {
        let mut mask = Image::filled(31, 11, [0.0, 0.0, 0.0, 1.0]);
        mask.data[2 * 31 + 3][1] = 1.0e-12;
        mask.data[7 * 31 + 21][0] = f32::NAN;
        let r = support(&mask, MatteKind::Luma).unwrap();
        assert_eq!((r.x0, r.y0, r.x1, r.y1), (3, 2, 22, 8));
        assert!(support(&mask, MatteKind::Alpha).is_none());
        assert!(support(&mask, MatteKind::LumaInverted).is_none());
        let a = support(&mask, MatteKind::AlphaInverted).unwrap();
        assert_eq!(a.x0, a.x1);
    }
}
