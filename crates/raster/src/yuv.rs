//! 8-bit BT.709 limited-range 4:2:0, the H.264 export's input. Shared by the export and by the
//! GPU compositor's tests, which hold its kernel to this function.

use rayon::prelude::*;

use crate::wide::wide;

/// `v / 255` for every 8-bit `v` (the same values as dividing).
pub const UNIT8: [f32; 256] = {
    let mut t = [0.0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as f32 / 255.0;
        i += 1;
    }
    t
};

/// `v.round()` for `0 <= v < 2^23`, the range the colour conversions round in: truncation and
/// the fraction are exact there, so this is `f32::round` without its libm call.
#[inline(always)]
pub fn round_pos(v: f32) -> f32 {
    let t = v as u32 as f32;
    if v - t >= 0.5 { t + 1.0 } else { t }
}

/// Pixels of a row converted together.
pub const BLOCK: usize = 16;

/// BT.709 of the pixels in `rgba`: the luma (0 to 1) through `code` into `luma`, and the Cb and
/// Cr differences (-0.5 to 0.5).
#[inline(always)]
pub fn luma_chroma<T, const N: usize>(rgba: &[[u8; 4]; N], luma: &mut [T; N], code: impl Fn(f32) -> T) -> [[f32; N]; 2] {
    let (mut r, mut g, mut b) = ([0.0; N], [0.0; N], [0.0; N]);
    for i in 0..N {
        [r[i], g[i], b[i]] = [UNIT8[rgba[i][0] as usize], UNIT8[rgba[i][1] as usize], UNIT8[rgba[i][2] as usize]];
    }
    let mut chroma = [[0.0; N]; 2];
    for i in 0..N {
        let l = 0.2126 * r[i] + 0.7152 * g[i] + 0.0722 * b[i];
        luma[i] = code(l);
        chroma[0][i] = (b[i] - l) / 1.8556;
        chroma[1][i] = (r[i] - l) / 1.5748;
    }
    chroma
}

/// Two rows of `N` pixels, an even number: `2 * out.len()` of them give the chroma `out`.
#[inline(always)]
fn chroma<T, const N: usize>(top: &[f32; N], bottom: &[f32; N], out: &mut [T], quantize: &impl Fn(f32) -> T) {
    for ((a, b), o) in top.as_chunks::<2>().0.iter().zip(bottom.as_chunks::<2>().0).zip(out) {
        *o = quantize(128.0 + 224.0 * (a[0] + a[1] + b[0] + b[1]) / 4.0);
    }
}

/// Convert two full, even-width RGBA8 rows to limited-range BT.709.
/// Supply two rows of Y and one half-width row each of U and V.
/// `quantize` takes a code in 8-bit units before rounding and scaling.
/// Each chroma cell is summed in raster order. Regrouping the sums
/// can change which way a half-step rounds.
pub fn yuv420_row_pair<T>(rgba: &[u8], y: &mut [T], u: &mut [T], v: &mut [T], quantize: impl Fn(f32) -> T) {
    wide(
        #[inline(always)]
        || row_pair_loops(rgba, y, u, v, quantize),
    )
}

#[inline(always)]
fn row_pair_loops<T>(rgba: &[u8], y: &mut [T], u: &mut [T], v: &mut [T], quantize: impl Fn(f32) -> T) {
    let pixels = rgba.as_chunks::<4>().0;
    let w = pixels.len() / 2;
    let (top, bottom) = pixels.split_at(w);
    let (yt, yb) = y.split_at_mut(w);
    let whole = w / BLOCK * BLOCK;
    rows::<T, BLOCK>([&top[..whole], &bottom[..whole]], [&mut yt[..whole], &mut yb[..whole]], [&mut u[..whole / 2], &mut v[..whole / 2]], &quantize);
    rows::<T, 2>([&top[whole..], &bottom[whole..]], [&mut yt[whole..], &mut yb[whole..]], [&mut u[whole / 2..], &mut v[whole / 2..]], &quantize);
}

/// [`yuv420_row_pair`] in blocks of `N` pixels (even).
#[inline(always)]
fn rows<T, const N: usize>([top, bottom]: [&[[u8; 4]]; 2], [yt, yb]: [&mut [T]; 2], [u, v]: [&mut [T]; 2], quantize: &impl Fn(f32) -> T) {
    let src = top.as_chunks::<N>().0.iter().zip(bottom.as_chunks::<N>().0);
    let luma = yt.as_chunks_mut::<N>().0.iter_mut().zip(yb.as_chunks_mut::<N>().0);
    for (((a, b), (ya, yb)), (u, v)) in src.zip(luma).zip(u.chunks_exact_mut(N / 2).zip(v.chunks_exact_mut(N / 2))) {
        let code = |l| quantize(16.0 + 219.0 * l);
        let (a, b) = (luma_chroma(a, ya, code), luma_chroma(b, yb, code));
        chroma(&a[0], &b[0], u, quantize);
        chroma(&a[1], &b[1], v, quantize);
    }
}

/// BT.709 limited-range 8-bit 4:2:0 from RGBA8 (2×2 chroma average; alpha ignored).
pub fn rgba_to_yuv420(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // Limited-range codes are in 16..=240. Here adding half then truncating
    // is exact for rounding, unlike for arbitrary inputs below 1.
    let code = |v: f32| (v + 0.5).clamp(1.0, 254.0) as u8;
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        if w.is_multiple_of(2) && h.is_multiple_of(2) {
            // Limited-range codes are in [16, 240], so adding half and truncating
            // rounds exactly as round_pos without needing the safety clamp.
            yuv420_row_pair(&rgba[cy * 8 * w..][..8 * w], yr, ur, vr, |x| crate::whole(x + 0.5) as u8);
            return;
        }
        let mut acc = vec![(0f32, 0f32, 0f32); cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate() {
            let src = &rgba[(cy * 2 + dy) * w * 4..][..w * 4];
            for (x, (s, yo)) in src.as_chunks::<4>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (UNIT8[s[0] as usize], UNIT8[s[1] as usize], UNIT8[s[2] as usize]);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *yo = code(16.0 + 219.0 * l);
                let a = &mut acc[x / 2];
                a.0 += (b - l) / 1.8556;
                a.1 += (r - l) / 1.5748;
                a.2 += 1.0;
            }
        }
        for (cx, a) in acc.iter().enumerate() {
            ur[cx] = code(128.0 + 224.0 * a.0 / a.2);
            vr[cx] = code(128.0 + 224.0 * a.1 / a.2);
        }
    });
}

/// The H.264 export's planes of `img` over `bg` (opaque): Y, then U and V, as
/// [`crate::Image::to_rgba8_over`] + [`rgba_to_yuv420`] produce them.
pub fn yuv420_over(img: &crate::Image, bg: [f32; 3]) -> Vec<u8> {
    let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
    rgba_to_yuv420(&img.to_rgba8_over(bg), img.width as usize, img.height as usize, &mut y, &mut u, &mut v);
    y.extend_from_slice(&u);
    y.extend_from_slice(&v);
    y
}

#[test]
fn yuv_rounds_half_codes_up_on_single_pixel_edges() {
    // Each RGB triple puts one channel exactly on a half-code boundary.
    let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
    for (rgb, channel, half) in [([166, 168, 0], 0, 149.5f32), ([127, 60, 56], 1, 119.5), ([77, 76, 0], 2, 131.5)] {
        let [r, g, b] = rgb;
        rgba_to_yuv420(&[r, g, b, 255], 1, 1, &mut y, &mut u, &mut v);
        assert_eq!([y[0], u[0], v[0]][channel], half.round() as u8);
    }
}
