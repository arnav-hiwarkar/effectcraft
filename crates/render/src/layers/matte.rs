//! Effective track matte support and compositing of resolved camera windows.

use super::{Coverage, EvalCtx, Image, Layer, MatteKind, Region, Renderer, color::PxRect, matte_factor, stencil};
use rayon::prelude::*;

type Landing = (Image, u32, u32);

impl Renderer<'_> {
    /// A special Advanced 3D layer has already taken its opacity and
    /// occlusion. Its provider can be another camera window or a 2D warp.
    pub(crate) fn composite_projected(&self, ctx: &EvalCtx, layer: &Layer, mut fill: Landing, canvas: &mut Image, projected: Option<Landing>) -> Region {
        let size = (canvas.width, canvas.height);
        let track = self.track_matte(ctx, layer);
        if layer.blend_mode.is_stencil() {
            // The camera already applied opacity. Synthesize transparent
            // source spans even outside both landed rectangles.
            let provider = track.map(|(m, kind)| {
                let (image, x, y) = projected.unwrap_or_else(|| self.matte_landing(ctx, m, size));
                (Coverage::placed(image, x, y), kind)
            });
            let source = Coverage::placed(fill.0, fill.1, fill.2);
            return stencil::blend(canvas, source, provider, layer.blend_mode, 1.0, layer.preserve_transparency);
        }
        let whole = layer.preserve_transparency && !canvas.data.par_iter().all(|p| p[3].is_finite());
        if whole && (fill.0.width, fill.0.height) != size {
            fill = (fill.0.crop(-i64::from(fill.1), -i64::from(fill.2), size.0, size.1), 0, 0);
        }
        if let Some((m, kind)) = track {
            // For a small fill, let the existing 2D warp clip a large
            // provider. For a large fill, try the opposite direction.
            let large = fill.0.data.len() > canvas.data.len() / 2;
            let mask = projected.or_else(|| (large && !whole).then(|| self.matte_landing(ctx, m, size)));
            fill = match mask {
                Some(mask) => {
                    let limit = if large && !whole { limit(&mask.0, mask.1, mask.2, kind, size) } else { None };
                    if let Some(r) = limit {
                        fill = restrict(fill, r);
                    }
                    let drawn = limit.map(|r| [r.x0 - mask.1, r.y0 - mask.2, r.x1 - mask.1, r.y1 - mask.2]);
                    Self::combine_matte(fill, mask, drawn, kind, size)
                }
                None => self.mask_crop(ctx, (m, kind), fill, size),
            };
        }
        self.blend_matted_crop(layer, fill, canvas, 1.0)
    }
}

/// A zero factor leaves finite alpha at zero, which the ordinary blend
/// skips. NaN or infinity can survive the multiply and must stay present.
fn restrict(fill: Landing, limit: PxRect) -> Landing {
    let (ref image, x, y) = fill;
    let r = limit.intersect(PxRect { x0: x, y0: y, x1: x + image.width, y1: y + image.height });
    let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
    if w as usize * h as usize > image.data.len() / 4 || !image.data.par_iter().all(|p| p[3].is_finite()) {
        return fill;
    }
    (image.crop(i64::from(r.x0) - i64::from(x), i64::from(r.y0) - i64::from(y), w, h), r.x0, r.y0)
}

/// Only a complete provider includes the exterior needed to restrict an
/// inverted fill. Transparent black outside a partial positive mask
/// already proves the limit without a scan.
pub(super) fn limit(mask: &Image, x: u32, y: u32, kind: MatteKind, size: (u32, u32)) -> Option<PxRect> {
    if (mask.width, mask.height) == size {
        support(mask, kind)
    } else if matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
        Some(PxRect { x0: x, y0: y, x1: x + mask.width, y1: y + mask.height })
    } else {
        None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonfinite_fill_can_survive_a_zero_factor_outside_the_window() {
        let mut fill = Image::filled(41, 27, [0.25; 4]);
        let mask = Image::filled(5, 4, [1.0; 4]);
        let size = (51, 37);
        let r = limit(&mask, 23, 11, MatteKind::Alpha, size).unwrap();
        let (small, x, y) = restrict((fill.clone(), 7, 6), r);
        assert_eq!((x, y, small.width, small.height), (23, 11, mask.width, mask.height));
        assert!(limit(&mask, 23, 11, MatteKind::AlphaInverted, size).is_none());
        fill.data[0][3] = f32::INFINITY;
        let original = restrict((fill, 7, 6), r);
        let (image, x, y) = Renderer::combine_matte(original, (mask, 23, 11), None, MatteKind::Alpha, size);
        assert_eq!((x, y), (7, 6));
        assert!(image.data[0][3].is_nan());
    }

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
