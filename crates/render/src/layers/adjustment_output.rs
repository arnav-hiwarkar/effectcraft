//! Only the final blend can ignore the result outside the coverage. The
//! effect stack has already run on its full, independently proven input.

use super::color::PxRect;
use super::{BlendMode, Coverage, Image, Layer, Region, Renderer, color, mix_adjustment, mix_covered_row};
use effectcraft_raster::{Px, hash_noise};
use rayon::prelude::*;

/// The input rectangle and the pixel in the result that corresponds to
/// its top left. A compact kernel result can use the coverage itself.
pub(super) struct Backdrop {
    pub(super) img: Image,
    pub(super) seen: PxRect,
    pub(super) shift: (i64, i64),
}

/// Translate one covered interval into result coordinates. Return its
/// intersection with the image and the length of its transparent prefix.
fn interval(start: u32, end: u32, shift: i64, limit: u32) -> (u32, u32, usize) {
    let at = |x| shift.saturating_add(i64::from(x));
    let clip = |x| at(x).clamp(0, i64::from(limit)) as u32;
    let before = at(start).saturating_neg().clamp(0, i64::from(end - start));
    (clip(start), clip(end), before as usize)
}

impl Renderer<'_> {
    /// A frame-changing effect can leave a larger image, a smaller one or
    /// both on different axes. Read its rows in place, including transparent
    /// samples outside the image, instead of re-framing it to canvas size.
    pub(super) fn blend_adjustment_output(
        &self,
        canvas: &mut Image,
        layer: &Layer,
        opacity: f32,
        matte: Option<&Coverage>,
        result: Backdrop,
    ) -> Region {
        let Backdrop { mut img, seen, shift: (dx, dy) } = result;
        let covered = matte.map_or(seen, Coverage::rect);
        let (x0, x1, left) = interval(covered.x0 - seen.x0, covered.x1 - seen.x0, dx, img.width);
        let (y0, y1, top) = interval(covered.y0 - seen.y0, covered.y1 - seen.y0, dy, img.height);
        if let Some(c) = self.pipe.to_blend() {
            // The transparent exterior is unchanged by colour conversion.
            color::convert_rect(&mut img, PxRect { x0, y0, x1, y1 }, &c);
        }
        let mode = layer.blend_mode;
        let seed = layer.id.0 as u32;
        // For an inverted patch on a white canvas, only its stored samples
        // need multiplication. Keep the plain blend for the opaque exterior.
        if mode != BlendMode::Normal
            && covered == seen
            && (dx, dy) == (0, 0)
            && (img.width, img.height) == (seen.x1 - seen.x0, seen.y1 - seen.y0)
            && matte.is_none_or(|m| m.opaque_extent.is_some())
        {
            if let Some(m) = matte {
                m.multiply(&mut img);
            }
            canvas.blend_from_at(&img, covered.x0, covered.y0, mode, opacity, seed);
            return Region::Rect(covered);
        }

        let dissolve = matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve);
        let stride = canvas.width as usize;
        let cols = covered.x0 as usize..covered.x1 as usize;
        let rows = &mut canvas.data[covered.y0 as usize * stride..covered.y1 as usize * stride];
        rows.par_chunks_mut(stride).enumerate().for_each(|(j, row)| {
            let mask = matte.map(|m| (m, covered.y0 as usize + j));
            let src = if let Some(y) = j.checked_sub(top).filter(|&y| y < (y1 - y0) as usize) {
                let start = (y0 as usize + y) * img.width as usize;
                &img.data[start + x0 as usize..start + x1 as usize]
            } else {
                &[]
            };
            let row = &mut row[cols.clone()];
            // Keep the common, fully backed Normal loop free of mode dispatch.
            if mode == BlendMode::Normal && src.len() == row.len() {
                mix_covered_row(row, src, mask, cols.start, |dst, pixel, alpha| {
                    *dst = mix_adjustment(*dst, *pixel, BlendMode::Normal, opacity, alpha, 0.5);
                });
                return;
            }
            let (start, patch) = mask.map_or((0, &[][..]), |(m, y)| m.row(y, cols.start, row.len()));
            let mix = |(i, dst): (usize, &mut Px), pixel| {
                let alpha = patch.get(i.wrapping_sub(start)).map_or(1.0, |m| m[3]);
                let noise = if dissolve { hash_noise(covered.x0 + i as u32, covered.y0 + j as u32, seed) } else { 0.5 };
                *dst = mix_adjustment(*dst, pixel, mode, opacity, alpha, noise);
            };
            let mut pixels = row.iter_mut().enumerate();
            for dst in pixels.by_ref().take(left) {
                mix(dst, [0.0; 4]);
            }
            for (&pixel, dst) in src.iter().zip(pixels.by_ref()) {
                mix(dst, pixel);
            }
            // Even a transparent sample can clear the backdrop (Normal or stencil).
            for dst in pixels {
                mix(dst, [0.0; 4]);
            }
        });
        Region::Rect(covered)
    }
}
