//! Restore the input raster SVT expects without a display-size float image.
//! The caller has already established opacity and finite pixels. Repeat edge
//! taps so interpolation cannot mix the project background into the border.

use effectcraft_raster::yuv::{Planes, rgba_to_yuv420_pair};
use effectcraft_raster::{Image, quantize_px_u8};
use rayon::prelude::*;

pub(super) fn i420(image: &Image, width: u32, height: u32) -> Option<Planes<u8>> {
    if image.is_empty() || width == 0 || height == 0 || (width | height) & 1 != 0 {
        return None;
    }
    let sx = f64::from(image.width) / f64::from(width);
    let sy = f64::from(image.height) / f64::from(height);
    let w = width as usize;
    let n = w.checked_mul(height as usize)?;
    let mut dst = Planes { y: vec![0; n], u: vec![0; n / 4], v: vec![0; n / 4] };
    let pairs = dst.y.par_chunks_mut(2 * w).zip(dst.u.par_chunks_mut(w / 2)).zip(dst.v.par_chunks_mut(w / 2));
    pairs.enumerate().for_each_init(
        || vec![0u8; w * 8],
        |bytes, (cy, ((luma, u), v))| {
            for (dy, line) in bytes.chunks_exact_mut(4 * w).enumerate() {
                let y = ((2 * cy + dy) as f64 + 0.5) * sy;
                for (x, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let p = image.sample_bilinear_clamped((x as f64 + 0.5) * sx, y);
                    *pixel = quantize_px_u8(p);
                }
            }
            rgba_to_yuv420_pair(bytes, luma, w, u, v);
        },
    );
    Some(dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_raster::yuv::{Frame420, Yuv420};

    #[test]
    fn odd_source_and_short_simd_tail_match_a_materialized_clamped_restore() {
        let mut src = Image::new(37, 19);
        for (i, pixel) in src.data.iter_mut().enumerate() {
            *pixel = [(i % 5) as f32 / 4.0, (i % 17) as f32 / 16.0, 0.25, 1.0];
        }
        let mut full = Image::new(74, 38);
        for (i, pixel) in full.data.iter_mut().enumerate() {
            *pixel = src.sample_bilinear_clamped((i % 74) as f64 * 0.5 + 0.25, (i / 74) as f64 * 0.5 + 0.25);
        }
        let Some(Frame420::Bits8(expected)) = Yuv420::default().over_pairs(&full, [0.0; 3]) else {
            panic!("expected 8-bit reference");
        };
        let actual = i420(&src, 74, 38).unwrap();
        assert_eq!((actual.y, actual.u, actual.v), (expected.y, expected.u, expected.v));
        assert!(i420(&src, 73, 38).is_none());
    }
}
