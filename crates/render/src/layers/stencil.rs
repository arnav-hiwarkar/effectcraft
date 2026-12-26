//! A stencil sees transparent source pixels even far outside its landing.
//! Keep the two placements independent and synthesize the exterior in rows.
use std::ops::Range;

use effectcraft_color::blend_pixel;
use effectcraft_raster::Px;
use rayon::prelude::*;

use super::{BlendMode, Coverage, Image, MatteKind, Region, apply_matte_pixel, join_rect};

impl Coverage {
    fn columns(&self, y: usize) -> Range<usize> {
        let r = self.rect();
        if (r.y0..r.y1).contains(&(y as u32)) { r.x0 as usize..r.x1 as usize } else { 0..0 }
    }

    fn sample(&self, x: usize, y: usize) -> Px {
        self.image.get(x as i64 - i64::from(self.x), y as i64 - i64::from(self.y))
    }
}

/// Only for positive finite layer opacity. Outside both placements the
/// source is +0 in every channel, even with an inverted track matte.
pub(super) fn blend(canvas: &mut Image, source: Coverage, matte: Option<(Coverage, MatteKind)>, mode: BlendMode, opacity: f32, preserve: bool) -> Region {
    let silhouette = matches!(mode, BlendMode::SilhouetteAlpha | BlendMode::SilhouetteLuma);
    let sparse = silhouette && !preserve;
    let bounds = matte.as_ref().map_or_else(|| source.rect(), |(mask, _)| join_rect(source.rect(), mask.rect()));
    let rows = if sparse { bounds.y0..bounds.y1 } else { 0..canvas.height };
    let outside = |span: &mut [Px]| {
        if preserve {
            // Zero times a nonfinite backdrop alpha need not be zero.
            for dst in span {
                let zero = 0.0 * dst[3] * opacity;
                *dst = blend_pixel(mode, *dst, [zero; 4], 0.5);
            }
        } else if !silhouette {
            // A memset would lose negative zero and turn infinities into zero.
            for dst in span {
                *dst = dst.map(|v| v * 0.0);
            }
        }
    };
    canvas.rows_mut().skip(rows.start as usize).take(rows.len()).for_each(|(y, row)| {
        let mut a = source.columns(y);
        let mut b = matte.as_ref().map_or(0..0, |(mask, _)| mask.columns(y));
        if a.start > b.start {
            std::mem::swap(&mut a, &mut b);
        }
        // Overlap must blend only once. Distant landings need no scratch
        // or matte samples for the gap between them.
        let mut cursor = 0usize;
        for span in [a, b] {
            let left = cursor.max(span.start);
            if left >= span.end {
                continue;
            }
            outside(&mut row[cursor..left]);
            for (x, dst) in (left..span.end).zip(&mut row[left..span.end]) {
                let mut src = source.sample(x, y);
                if let Some((mask, kind)) = &matte {
                    apply_matte_pixel(&mut src, mask.sample(x, y), *kind);
                }
                if preserve {
                    for c in &mut src {
                        *c *= dst[3];
                    }
                }
                *dst = blend_pixel(mode, *dst, src.map(|v| v * opacity), 0.5);
            }
            cursor = span.end;
        }
        outside(&mut row[cursor..]);
    });
    if !sparse {
        Region::Full
    } else if bounds.x0 >= bounds.x1 || bounds.y0 >= bounds.y1 {
        Region::Empty
    } else {
        Region::Rect(bounds)
    }
}
