//! BT.709 limited-range 4:2:0, the input of the H.264, HEVC, AV1 and VP9 exports. Shared by the
//! export and by the GPU compositor's tests, which hold its kernel to these functions.

use rayon::prelude::*;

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

/// Convert the complete 2×2 cells of two RGBA8 rows to limited-range BT.709.
/// Supply two rows of Y and one half-width row each of U and V. At odd
/// widths the last column and its chroma are left for the caller.
/// `quantize` takes a code in 8-bit units before rounding and scaling.
/// Each chroma cell is summed in raster order. Regrouping the sums
/// can change which way a half-step rounds.
pub fn yuv420_row_pair<T>(rgba: &[u8], y: &mut [T], u: &mut [T], v: &mut [T], quantize: impl Fn(f32) -> T) {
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
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        rows_420(&rgba[cy * 8 * w..][..4 * yr.len()], w, yr, ur, vr, code8);
    });
}

// Limited-range codes are in [16, 240], so adding half and truncating rounds exactly.
#[inline(always)]
fn code8(x: f32) -> u8 {
    crate::whole(x + 0.5) as u8
}

/// One chroma row and the one or two luma rows it covers. At odd edges only the
/// pixels present contribute, in the same raster order as the full cells.
fn rows_420<T>(rgba: &[u8], w: usize, y: &mut [T], u: &mut [T], v: &mut [T], code: impl Fn(f32) -> T) {
    let full = if y.len() == 2 * w {
        yuv420_row_pair(rgba, y, u, v, &code);
        w / 2
    } else {
        0
    };
    let px = rgba.as_chunks::<4>().0;
    for (cx, (u, v)) in u.iter_mut().zip(v).enumerate().skip(full) {
        let (mut cb, mut cr, mut n) = (0.0, 0.0, 0.0);
        for (src, dst) in px.chunks_exact(w).zip(y.chunks_exact_mut(w)) {
            for (s, yo) in src[2 * cx..].iter().zip(&mut dst[2 * cx..]).take(2) {
                let (r, g, b) = (UNIT8[s[0] as usize], UNIT8[s[1] as usize], UNIT8[s[2] as usize]);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *yo = code(16.0 + 219.0 * l);
                cb += (b - l) / 1.8556;
                cr += (r - l) / 1.5748;
                n += 1.0;
            }
        }
        *u = code(128.0 + 224.0 * cb / n);
        *v = code(128.0 + 224.0 * cr / n);
    }
}

/// BT.709 limited-range 4:2:0 planes at `bits` (8 or 10) from RGBA8 (2×2 chroma average;
/// alpha ignored). Chroma planes are `ceil(w/2)` × `ceil(h/2)`.
pub fn rgba_to_yuv420_bits(rgba: &[u8], w: usize, h: usize, bits: u8, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let scale = (1u32 << (bits - 8)) as f32;
    let (lo, hi) = (scale, 254.0 * scale + (scale - 1.0));
    // Limited-range 8/10-bit codes are positive and well below 1024.
    // Add half after scaling, then truncate with the existing range limits.
    let code = |v: f32| (v * scale + 0.5).clamp(lo, hi) as u16;
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        if w.is_multiple_of(2) && h.is_multiple_of(2) && matches!(bits, 8 | 10) {
            // Scale the unrounded code. Both depths stay in the positive
            // limited range, so truncating after adding half rounds exactly.
            yuv420_row_pair(&rgba[cy * 8 * w..][..8 * w], yr, ur, vr, |x| crate::whole(x * scale + 0.5) as u16);
            return;
        }
        let rows = yr.len() / w;
        let mut acc = vec![(0f32, 0f32, 0f32); cw];
        for dy in 0..rows {
            let src = &rgba[(cy * 2 + dy) * w * 4..][..w * 4];
            for x in 0..w {
                let (r, g, b) = (src[x * 4] as f32 / 255.0, src[x * 4 + 1] as f32 / 255.0, src[x * 4 + 2] as f32 / 255.0);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                yr[dy * w + x] = code(16.0 + 219.0 * l);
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

/// The planes of a 4:2:0 frame, rows without padding: luma, then the two chroma planes at half
/// its size (rounded up).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Planes<T> {
    pub y: Vec<T>,
    pub u: Vec<T>,
    pub v: Vec<T>,
}

impl<T> Planes<T> {
    /// Whether the planes are those of a `w`×`h` frame.
    pub fn fits(&self, w: u32, h: u32) -> bool {
        let chroma = w.div_ceil(2) as usize * h.div_ceil(2) as usize;
        self.y.len() == w as usize * h as usize && self.u.len() == chroma && self.v.len() == chroma
    }
}

/// A 4:2:0 frame of 8-bit codes, or of 10-bit codes in the low bits of 16-bit words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame420 {
    Bits8(Planes<u8>),
    Bits10(Planes<u16>),
}

impl Frame420 {
    /// Whether the planes are those of a `w`×`h` frame.
    pub fn fits(&self, w: u32, h: u32) -> bool {
        match self {
            Frame420::Bits8(p) => p.fits(w, h),
            Frame420::Bits10(p) => p.fits(w, h),
        }
    }
}

/// The codes of an encoder's 4:2:0 frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Codes420 {
    /// 8 bits ([`rgba_to_yuv420`]).
    #[default]
    Eight,
    /// 8 bits, with the chroma of each cell's mean colour ([`rgba_to_yuv420_mean`], VP9).
    EightMean,
    /// 10 bits ([`rgba_to_yuv420_bits`]).
    Ten,
}

/// How an encoder takes its 4:2:0 frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Yuv420 {
    pub codes: Codes420,
    /// Whether [`Yuv420::over`] dithers the colour on its way to 8 bits ([`crate::dither_u8`]).
    pub dither: bool,
}

impl From<Codes420> for Yuv420 {
    fn from(codes: Codes420) -> Self {
        Yuv420 { codes, dither: false }
    }
}

impl Yuv420 {
    /// The planes of an RGBA8 frame (alpha ignored).
    pub fn convert(self, rgba: &[u8], w: usize, h: usize) -> Frame420 {
        match self.codes {
            Codes420::Eight => {
                let mut p = Planes::default();
                rgba_to_yuv420(rgba, w, h, &mut p.y, &mut p.u, &mut p.v);
                Frame420::Bits8(p)
            }
            Codes420::EightMean => Frame420::Bits8(rgba_to_yuv420_mean(rgba, w, h)),
            Codes420::Ten => {
                let mut p = Planes::default();
                rgba_to_yuv420_bits(rgba, w, h, 10, &mut p.y, &mut p.u, &mut p.v);
                Frame420::Bits10(p)
            }
        }
    }

    /// The planes of `img` over `bg` (opaque): [`crate::Image::to_rgba8_over`] or
    /// [`crate::Image::to_rgba8_over_dithered`], then [`Yuv420::convert`].
    pub fn over(self, img: &crate::Image, bg: [f32; 3]) -> Frame420 {
        self.over_at_size(img, bg, img.width, img.height)
    }

    /// As [`Self::over`], cropping or padding the right and bottom with black
    /// *after* compositing, as when fitting a rendered frame to a codec's size.
    pub fn over_at_size(self, img: &crate::Image, bg: [f32; 3], w: u32, h: u32) -> Frame420 {
        let size = (w as usize, h as usize);
        match self.codes {
            Codes420::Eight => Frame420::Bits8(self.pack_rows(img, bg, size, |rgba, w, y, u, v| rows_420(rgba, w, y, u, v, code8))),
            Codes420::EightMean => Frame420::Bits8(self.pack_rows(img, bg, size, mean_rows)),
            // Scale the unrounded code, exactly as in rgba_to_yuv420_bits.
            Codes420::Ten => Frame420::Bits10(self.pack_rows(img, bg, size, |rgba, w, y, u, v| {
                rows_420(rgba, w, y, u, v, |x| crate::whole(x * 4.0 + 0.5) as u16);
            })),
        }
    }

    /// Pack only the two rows needed for the current chroma row. Each Rayon
    /// task reuses its scratch across pairs, and writes directly to the planes.
    fn pack_rows<T: Default + Copy + Send>(
        self,
        img: &crate::Image,
        bg: [f32; 3],
        (w, h): (usize, usize),
        convert: impl Fn(&[u8], usize, &mut [T], &mut [T], &mut [T]) + Sync,
    ) -> Planes<T> {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut p = Planes { y: vec![T::default(); w * h], u: vec![T::default(); cw * ch], v: vec![T::default(); cw * ch] };
        if w == 0 || h == 0 {
            return p;
        }
        let stride = img.width as usize;
        let width = w.min(stride);
        p.y.par_chunks_mut(2 * w).zip(p.u.par_chunks_mut(cw).zip(p.v.par_chunks_mut(cw))).enumerate().with_min_len(4).for_each_init(
            || vec![0; 8 * w],
            |scratch, (cy, (y, (u, v)))| {
                let rgba = &mut scratch[..4 * y.len()];
                for (dy, row) in rgba.chunks_exact_mut(4 * w).enumerate() {
                    let py = 2 * cy + dy;
                    if py >= img.height as usize {
                        row.fill(0);
                        continue;
                    }
                    // The unused right edge stays zero from scratch allocation.
                    let src = &img.data[py * stride..][..width];
                    let dst = &mut row[..4 * width];
                    if self.dither {
                        crate::dither_row(src, dst, py as u32, |p| crate::over_background(p, bg));
                    } else {
                        crate::Pack::Over(bg).write(src, dst);
                    }
                }
                convert(rgba, w, y, u, v);
            },
        );
        p
    }
}

/// BT.709 limited-range 8-bit 4:2:0 from RGBA8 with the chroma of each cell's mean colour: the
/// bytes of `craft_video::vp9::rgba_to_yuv420`. A cell over the edge repeats the last column or
/// row.
pub fn rgba_to_yuv420_mean(rgba: &[u8], w: usize, h: usize) -> Planes<u8> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut p = Planes { y: vec![0; w * h], u: vec![0; cw * ch], v: vec![0; cw * ch] };
    if w == 0 || h == 0 {
        return p;
    }
    p.y.par_chunks_mut(w * 2).zip(p.u.par_chunks_mut(cw).zip(p.v.par_chunks_mut(cw))).zip(rgba.par_chunks(w * 8)).for_each(|((yr, (ur, vr)), src)| {
        mean_rows(src, w, yr, ur, vr);
    });
    p
}

fn mean_rows(rgba: &[u8], w: usize, yr: &mut [u8], ur: &mut [u8], vr: &mut [u8]) {
    let src = rgba.as_chunks::<4>().0;
    let colour = |p: &[u8; 4]| [UNIT8[p[0] as usize], UNIT8[p[1] as usize], UNIT8[p[2] as usize]];
    let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    for (y, p) in yr.iter_mut().zip(src) {
        *y = code8(16.0 + 219.0 * luma(colour(p)));
    }
    let (top, bottom) = src.split_at(w);
    let bottom = if bottom.is_empty() { top } else { bottom };
    for ((a, b), (u, v)) in top.chunks(2).zip(bottom.chunks(2)).zip(ur.iter_mut().zip(vr)) {
        let mut mean = [0f32; 3];
        for p in [a.first(), a.last(), b.first(), b.last()].into_iter().flatten() {
            for (m, c) in mean.iter_mut().zip(colour(p)) {
                *m += c / 4.0;
            }
        }
        let l = luma(mean);
        *u = code8(128.0 + 224.0 * ((mean[2] - l) / 1.8556));
        *v = code8(128.0 + 224.0 * ((mean[0] - l) / 1.5748));
    }
}

#[test]
fn packed_row_pairs_match_compositing_the_whole_image_first() {
    let bg = [0.017, 0.49, 0.83];
    // Include incomplete cells, a block with a tail and multiple dither rows per task.
    for (w, h) in [(1, 1), (1, 17), (18, 1), (17, 6), (32, 9), (35, 37), (64, 48)] {
        for opaque in [true, false] {
            let mut img = crate::Image::new(w, h);
            for (i, p) in img.data.iter_mut().enumerate() {
                let a = if opaque { 1.0 } else { [0.0, 0.001, 0.3, 0.91, 1.0][i % 5] };
                let c = |k: usize| (i * k % 1021) as f32 / 1020.0;
                *p = [c(71) * a, c(139) * a, (c(37) * 1.5 - 0.25) * a, a];
            }
            for dither in [false, true] {
                let rgba = if dither { img.to_rgba8_over_dithered(bg) } else { img.to_rgba8_over(bg) };
                for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
                    let to = Yuv420 { codes, dither };
                    let reference = to.convert(&rgba, w as usize, h as usize);
                    assert_eq!(to.over(&img, bg), reference, "{w}x{h}, {to:?}, opaque={opaque}");
                }
            }
        }
    }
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
