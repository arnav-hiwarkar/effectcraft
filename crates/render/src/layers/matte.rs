//! Effective track matte support and compositing of resolved camera windows.

use super::{EvalCtx, Image, Layer, MatteKind, Renderer, color::PxRect, matte_factor};
use rayon::prelude::*;

type Landing = (Image, u32, u32);

impl Renderer<'_> {
    /// A special Advanced 3D layer has already taken its opacity and
    /// occlusion. Its provider can be another camera window or a 2D warp.
    pub(crate) fn composite_projected(&self, ctx: &EvalCtx, layer: &Layer, mut fill: Landing, canvas: &mut Image, projected: Option<Landing>) {
        let size = (canvas.width, canvas.height);
        if (fill.0.width, fill.0.height) != size
            && (layer.blend_mode.is_stencil() || (layer.preserve_transparency && !canvas.data.par_iter().all(|p| p[3].is_finite())))
        {
            fill = (fill.0.crop(-i64::from(fill.1), -i64::from(fill.2), size.0, size.1), 0, 0);
        }
        if let Some((m, kind)) = self.track_matte(ctx, layer) {
            fill = match projected {
                Some(mask) => Self::combine_matte(fill, mask, None, kind, size),
                None => self.mask_crop(ctx, (m, kind), fill, size),
            };
        }
        self.blend_matted_crop(layer, fill, canvas, 1.0);
    }
}

/// Exact support of a canvas-sized mask in its final space. Never use
/// alpha bounds for luma, nor a visibility threshold for faint edges.
/// A NaN factor participates even where the foreground is transparent.
pub(super) fn support(mask: &Image, kind: MatteKind) -> Option<PxRect> {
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
