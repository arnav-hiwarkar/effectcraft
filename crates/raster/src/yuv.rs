//! BT.709 limited-range 4:2:0, the input of the H.264, HEVC, AV1 and VP9 exports. Shared by the
//! export and by the GPU compositor's tests, which hold its kernel to these functions.

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod dispatch;
pub mod surface;

#[cfg(test)]
mod tests;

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
    matrix(rgba, luma, code, |x| UNIT8[x as usize])
}

// Split 1/255 into an exact leading term and a small residual. A single
// rounded reciprocal changes some half codes. The split matches division
// for every byte and lets SIMD lanes normalize without indexed loads.
#[cfg(any(test, target_arch = "x86_64"))]
#[inline(always)]
fn unit(x: u8) -> f32 {
    let t = f32::from(x) * (1.0 / 256.0);
    t.mul_add(1.0 / 255.0, t)
}

#[inline(always)]
fn matrix<T, const N: usize>(rgba: &[[u8; 4]; N], luma: &mut [T; N], code: impl Fn(f32) -> T, normalize: impl Fn(u8) -> f32) -> [[f32; N]; 2] {
    let (mut r, mut g, mut b) = ([0.0; N], [0.0; N], [0.0; N]);
    for i in 0..N {
        [r[i], g[i], b[i]] = [normalize(rgba[i][0]), normalize(rgba[i][1]), normalize(rgba[i][2])];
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
    yuv420_row_pair_strided(rgba, y, rgba.len() / 8, u, v, quantize);
}

/// Convert two tightly packed, even-width RGBA8 rows into part of an 8-bit 4:2:0 picture.
/// Each output starts at the first affected sample. For a patch width of `w`, supply
/// at least `stride + w` Y bytes and `w / 2` U and V bytes, with `stride >= w`.
pub fn rgba_to_yuv420_pair(rgba: &[u8], y: &mut [u8], stride: usize, u: &mut [u8], v: &mut [u8]) {
    // Limited-range codes are in [16, 240], so adding half and truncating
    // rounds exactly as round_pos without needing the safety clamp.
    let cw = rgba.len() / 16;
    yuv420_row_pair_strided(rgba, y, stride, &mut u[..cw], &mut v[..cw], |x| crate::whole(x + 0.5) as u8);
}

/// Like [`yuv420_row_pair`] for a subrange of a wider output. Slice each
/// plane at the first affected sample and supply the full luma stride in
/// samples. Both chroma slices must cover exactly the converted cells.
pub fn yuv420_row_pair_strided<T>(rgba: &[u8], y: &mut [T], stride: usize, u: &mut [T], v: &mut [T], quantize: impl Fn(f32) -> T) {
    let pixels = rgba.as_chunks::<4>().0;
    let (top, bottom) = pixels.split_at(pixels.len() / 2);
    let (yt, yb) = y.split_at_mut(stride);
    complete_cells([top, bottom], [yt, yb], [u, v], &quantize);
}

fn complete_cells<T>([top, bottom]: [&[[u8; 4]]; 2], [yt, yb]: [&mut [T]; 2], [u, v]: [&mut [T]; 2], quantize: &impl Fn(f32) -> T) {
    let whole = blocks([top, bottom], [&mut *yt, &mut *yb], [&mut *u, &mut *v], quantize);
    let tail = [&top[whole..], &bottom[whole..]];
    let dst = [&mut yt[whole..], &mut yb[whole..]];
    rows::<T, 2>(tail, dst, [&mut u[whole / 2..], &mut v[whole / 2..]], quantize, |x| UNIT8[x as usize]);
}

/// Return the number of columns actually converted. The source rows bound
/// every zip even for a patch inside a wider luma destination.
#[inline]
fn blocks<T>(src: [&[[u8; 4]]; 2], dst: [&mut [T]; 2], uv: [&mut [T]; 2], quantize: &impl Fn(f32) -> T) -> usize {
    let width = src[0].len();
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if let Some(cpu) = dispatch::detect(width) {
        return dispatch::planar(cpu, src, dst, uv, quantize);
    }
    if width >= BLOCK {
        rows::<T, BLOCK>(src, dst, uv, quantize, |x| UNIT8[x as usize]);
    }
    width / BLOCK * BLOCK
}

/// [`yuv420_row_pair`] in blocks of `N` pixels (even).
#[inline(always)]
fn rows<T, const N: usize>(
    [top, bottom]: [&[[u8; 4]]; 2],
    [yt, yb]: [&mut [T]; 2],
    [u, v]: [&mut [T]; 2],
    quantize: &impl Fn(f32) -> T,
    normalize: impl Fn(u8) -> f32 + Copy,
) {
    let src = top.as_chunks::<N>().0.iter().zip(bottom.as_chunks::<N>().0);
    let luma = yt.as_chunks_mut::<N>().0.iter_mut().zip(yb.as_chunks_mut::<N>().0);
    for (((a, b), (ya, yb)), (u, v)) in src.zip(luma).zip(u.chunks_exact_mut(N / 2).zip(v.chunks_exact_mut(N / 2))) {
        let code = |l| quantize(16.0 + 219.0 * l);
        let (a, b) = (matrix(a, ya, code, normalize), matrix(b, yb, code, normalize));
        chroma(&a[0], &b[0], u, quantize);
        chroma(&a[1], &b[1], v, quantize);
    }
}

/// BT.709 limited-range 8-bit 4:2:0 from RGBA8 (2×2 chroma average; alpha ignored).
pub fn rgba_to_yuv420(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    convert(rgba, w, h, y, u, v, |x| crate::whole(x + 0.5) as u8);
}

/// BT.709 limited-range 4:2:0 planes at `bits` (8 or 10) from RGBA8 (2×2 chroma average;
/// alpha ignored). Chroma planes are `ceil(w/2)` × `ceil(h/2)`.
pub fn rgba_to_yuv420_bits(rgba: &[u8], w: usize, h: usize, bits: u8, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) {
    // Keep the two movie scales constant inside each target-feature loop.
    // Limited-range codes fit both depths. Scale before rounding.
    match bits {
        8 => convert(rgba, w, h, y, u, v, |x| crate::whole(x + 0.5) as u16),
        10 => convert(rgba, w, h, y, u, v, |x| crate::whole(4.0 * x + 0.5) as u16),
        _ => {
            let scale = (1u32 << (bits - 8)) as f32;
            let (lo, hi) = (scale, 254.0 * scale + (scale - 1.0));
            convert(rgba, w, h, y, u, v, |x| (x * scale + 0.5).clamp(lo, hi) as u16);
        }
    }
}

/// A title or panel may have long runs of identical row pairs. Require
/// repeats away from the top as well, so a letterbox alone rarely changes
/// scheduling. These probes only choose the algorithm, never the pixels.
fn repeating_pairs(rgba: &[u8], w: usize, h: usize) -> bool {
    if w < 128 || h < 16 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || rgba.len() / 4 / w < h {
        return false;
    }
    let pair = 8 * w;
    let repeats = |i: usize| {
        let start = i * pair;
        rgba[start..start + pair] == rgba[start + pair..start + 2 * pair]
    };
    repeats(0) && (repeats(h / 6) || repeats(h / 3))
}

/// Reuse only complete, byte-identical pairs within this band. In particular
/// a match on the top row alone cannot establish either chroma plane.
fn convert_band<T: Copy>(rgba: &[u8], w: usize, [y, u, v]: [&mut [T]; 3], code: &impl Fn(f32) -> T) {
    let mut cached: Option<(&[u8], [&[T]; 3])> = None;
    let planes = y.chunks_exact_mut(2 * w).zip(u.chunks_exact_mut(w / 2)).zip(v.chunks_exact_mut(w / 2));
    for (src, ((y, u), v)) in rgba.chunks_exact(8 * w).zip(planes) {
        if let Some((prior, [luma, cb, cr])) = cached
            && src == prior
        {
            y.copy_from_slice(luma);
            u.copy_from_slice(cb);
            v.copy_from_slice(cr);
        } else {
            yuv420_row_pair(src, y, u, v, code);
            cached = Some((src, [y, u, v]));
        }
    }
}

fn convert<T: Default + Copy + Send>(rgba: &[u8], w: usize, h: usize, y: &mut Vec<T>, u: &mut Vec<T>, v: &mut Vec<T>, code: impl Fn(f32) -> T + Sync) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.resize(w * h, T::default());
    u.resize(cw * ch, T::default());
    v.resize(cw * ch, T::default());
    if w == 0 || h == 0 {
        return;
    }
    if repeating_pairs(rgba, w, h) {
        let band = (ch / rayon::current_num_threads()).min(16);
        if band > 1 {
            let planes = y.par_chunks_mut(2 * w * band).zip(u.par_chunks_mut(cw * band)).zip(v.par_chunks_mut(cw * band));
            planes.zip(rgba.par_chunks(8 * w * band)).for_each(|(((y, u), v), src)| convert_band(src, w, [y, u, v], &code));
            return;
        }
    }
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let src = &rgba.as_chunks::<4>().0[cy * 2 * w..][..yr.len()];
        packed_rows(src, w, w, [yr, ur, vr], &code);
    });
}

// One or two tightly packed source rows. The destination may begin partway
// along a wider row, so the final luma chunk can be shorter than the stride.
fn packed_rows<T>(src: &[[u8; 4]], w: usize, stride: usize, [yr, ur, vr]: [&mut [T]; 3], code: &impl Fn(f32) -> T) {
    let start = if src.len() == 2 * w {
        let (top, bottom) = src.split_at(w);
        let (yt, yb) = yr.split_at_mut(stride);
        let even = w & !1;
        complete_cells([&top[..even], &bottom[..even]], [yt, yb], [ur, vr], code);
        even
    } else {
        0
    };
    // Only the last column or unpaired final row needs partial cells.
    // Neither repeat missing pixels nor allocate an accumulator row.
    for x in (start..w).step_by(2) {
        let mut cb = 0.0;
        let mut cr = 0.0;
        let cols = (w - x).min(2);
        for (row, dst) in src.chunks_exact(w).zip(yr.chunks_mut(stride)) {
            for i in x..x + cols {
                let [r, g, b] = [0, 1, 2].map(|c| UNIT8[row[i][c] as usize]);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                dst[i] = code(16.0 + 219.0 * l);
                cb += (b - l) / 1.8556;
                cr += (r - l) / 1.5748;
            }
        }
        let count = (cols * (src.len() / w)) as f32;
        ur[x / 2] = code(128.0 + 224.0 * cb / count);
        vr[x / 2] = code(128.0 + 224.0 * cr / count);
    }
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

    /// Like [`Self::over`], but keep just two short runs of RGBA8 on the stack.
    /// Only for difference-averaging matrices. Ten here goes through byte
    /// RGB. Deep Main10 has its own float path.
    pub fn over_pairs(self, img: &crate::Image, bg: [f32; 3]) -> Option<Frame420> {
        self.over_pairs_fitted(img, bg, img.width, img.height)
    }

    /// Like [`Self::over_pairs`] with top-left crop or black padding to the
    /// coded size. Composite only real pixels over the background. Padding
    /// participates in chroma, samples beyond an odd coded edge do not.
    pub fn over_pairs_fitted(self, img: &crate::Image, bg: [f32; 3], w: u32, h: u32) -> Option<Frame420> {
        if self.codes == Codes420::EightMean {
            return None;
        }
        self.over_movie_fitted(img, bg, w, h)
    }

    /// Pack opaque movie input in bounded runs with the encoder's chroma convention.
    /// Mean-colour VP9 repeats the coded edge, unlike difference-averaged planes.
    pub fn over_movie_fitted(self, img: &crate::Image, bg: [f32; 3], w: u32, h: u32) -> Option<Frame420> {
        let size = (w as usize, h as usize);
        if img.is_empty() || (img.width as usize).checked_mul(img.height as usize)? != img.data.len() {
            return None;
        }
        // Both the two-row stride and a plane of 16-bit words must fit.
        if w == 0 || h == 0 || size.0.checked_mul(size.1)? > isize::MAX as usize / 2 {
            return None;
        }
        match self.codes {
            Codes420::Eight => Some(Frame420::Bits8(over_pairs(img, bg, self.dither, size, |x| crate::whole(x + 0.5) as u8))),
            Codes420::Ten => Some(Frame420::Bits10(over_pairs(img, bg, self.dither, size, |x| crate::whole(4.0 * x + 0.5) as u16))),
            Codes420::EightMean => Some(Frame420::Bits8(over_runs(img, bg, self.dither, size, mean_rows))),
        }
    }

    /// The planes of `img` over `bg` (opaque): [`crate::Image::to_rgba8_over`] or
    /// [`crate::Image::to_rgba8_over_dithered`], then [`Yuv420::convert`].
    pub fn over(self, img: &crate::Image, bg: [f32; 3]) -> Frame420 {
        let rgba = if self.dither { img.to_rgba8_over_dithered(bg) } else { img.to_rgba8_over(bg) };
        self.convert(&rgba, img.width as usize, img.height as usize)
    }
}

// Probe the ends to reject busy runs cheaply. Acceptance requires identical
// RGBA bits throughout and, for deep renders, identical bytes at both ends
// of the monotone dither threshold range.
#[inline]
fn constant_over(row: &[crate::Px], bg: [f32; 3], dither: bool) -> bool {
    let first = row[0];
    if first != row[row.len() - 1] || (dither && !crate::uniform_dither_over(first, bg)) {
        return false;
    }
    let bits = first.map(f32::to_bits);
    let mut diff = 0;
    for p in row {
        for c in 0..4 {
            diff |= bits[c] ^ p[c].to_bits();
        }
    }
    diff == 0
}

fn over_pairs<T: Default + Copy + Send>(
    img: &crate::Image,
    bg: [f32; 3],
    dither: bool,
    (w, h): (usize, usize),
    quantize: impl Fn(f32) -> T + Sync,
) -> Planes<T> {
    over_runs(img, bg, dither, (w, h), |src, len, stride, planes| packed_rows(src, len, stride, planes, &quantize))
}

// The previous pair stays borrowed only within its own band. Check the ends
// before the full comparison so a dense row can reject cheaply. Compare raw
// components including alpha, with no hash or visibility threshold.
fn same_float_pair(a: &[crate::Px], b: &[crate::Px]) -> bool {
    if a.len() != b.len() || a.first() != b.first() || a.last() != b.last() {
        return false;
    }
    let mut diff = 0;
    for (x, y) in a.iter().zip(b) {
        for c in 0..4 {
            diff |= x[c].to_bits() ^ y[c].to_bits();
        }
    }
    diff == 0
}

fn over_runs<T: Default + Copy + Send>(
    img: &crate::Image,
    bg: [f32; 3],
    dither: bool,
    (w, h): (usize, usize),
    write: impl Fn(&[[u8; 4]], usize, usize, [&mut [T]; 3]) + Sync,
) -> Planes<T> {
    const RUN: usize = 8 * BLOCK;
    let iw = img.width as usize;
    let cw = w.div_ceil(2);
    let chroma = cw * h.div_ceil(2);
    let mut p = Planes { y: vec![T::default(); w * h], u: vec![T::default(); chroma], v: vec![T::default(); chroma] };
    let convert_pair = |cy: usize, ys: &mut [T], us: &mut [T], vs: &mut [T]| {
        let rows = ys.len() / w;
        let mut bytes = [0; 8 * RUN];
        for x in (0..w).step_by(RUN) {
            let len = RUN.min(w - x);
            // Horizontal repetition only. The rows can have different luma.
            // Keep mixed padding and incomplete right cells on the full path.
            let repeat = len >= 2 * BLOCK
                && len.is_multiple_of(2)
                && x + len <= iw
                && 2 * cy + rows <= img.height as usize
                && (0..rows).all(|dy| {
                    let start = (2 * cy + dy) * iw + x;
                    constant_over(&img.data[start..start + len], bg, dither)
                });
            let take = if repeat { 2 } else { len };
            let rgba = &mut bytes[..4 * rows * take];
            let visible = take.min(iw.saturating_sub(x));
            for (dy, dst) in rgba.chunks_exact_mut(4 * take).enumerate() {
                let y = 2 * cy + dy;
                if y >= img.height as usize || visible == 0 {
                    dst.fill(0);
                    continue;
                }
                let start = y * iw + x;
                let src = &img.data[start..start + visible];
                let (active, pad) = dst.split_at_mut(4 * visible);
                pad.fill(0);
                if dither {
                    for (i, (pixel, out)) in src.iter().zip(active.as_chunks_mut::<4>().0).enumerate() {
                        *out = crate::dither_over_at(*pixel, bg, (x + i) as u32, y as u32);
                    }
                } else {
                    crate::Pack::Over(bg).write(src, active);
                }
            }
            let end = (x + take).div_ceil(2);
            let planes = [&mut ys[x..], &mut us[x / 2..end], &mut vs[x / 2..end]];
            write(rgba.as_chunks::<4>().0, take, w, planes);
            if repeat {
                for row in ys.chunks_exact_mut(w) {
                    let sample = row[x];
                    row[x + 2..x + len].fill(sample);
                }
                for plane in [&mut *us, &mut *vs] {
                    let sample = plane[x / 2];
                    plane[end..(x + len) / 2].fill(sample);
                }
            }
        }
    };

    // Dither uses absolute y. Probes only choose a schedule. Look for a
    // patterned repeat away from the top: flat rows already skip nearly
    // all conversions horizontally, without reading another float pair.
    let band = (h / 2 / rayon::current_num_threads()).min(16);
    let repeats = |i: usize| {
        let start = 2 * w * i;
        let (a, b) = img.data[start..start + 4 * w].split_at(2 * w);
        a.chunks_exact(w).any(|row| row.chunks(RUN).any(|run| run[0] != run[run.len() / 2])) && same_float_pair(a, b)
    };
    if !dither && w == iw && h == img.height as usize && w >= 128 && h >= 16 && band > 1 && (repeats(h / 6) || repeats(h / 3)) {
        let bands = p.y.par_chunks_mut(2 * w * band).zip(p.u.par_chunks_mut(cw * band)).zip(p.v.par_chunks_mut(cw * band));
        bands.enumerate().for_each(|(index, ((y, u), v))| {
            let mut cached: Option<(&[crate::Px], [&[T]; 3])> = None;
            let pairs = y.chunks_mut(2 * w).zip(u.chunks_mut(cw)).zip(v.chunks_mut(cw));
            for (offset, ((ys, us), vs)) in pairs.enumerate() {
                let cy = index * band + offset;
                let src = &img.data[2 * w * cy..][..ys.len()];
                if let Some((prior, [luma, cb, cr])) = cached
                    && same_float_pair(src, prior)
                {
                    ys.copy_from_slice(luma);
                    us.copy_from_slice(cb);
                    vs.copy_from_slice(cr);
                } else {
                    convert_pair(cy, ys, us, vs);
                    cached = Some((src, [ys, us, vs]));
                }
            }
        });
    } else {
        let dst = p.y.par_chunks_mut(2 * w).zip(p.u.par_chunks_mut(cw)).zip(p.v.par_chunks_mut(cw));
        dst.enumerate().for_each(|(cy, ((ys, us), vs))| convert_pair(cy, ys, us, vs));
    }
    p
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
    let px = rgba.as_chunks::<4>().0;
    // Each Rayon job can borrow its last converted pair. Output chunks are
    // disjoint. The borrows end with the job. A single trailing row must
    // form its own chroma even when it matches the preceding top row.
    type Pair<'a> = (&'a [[u8; 4]], &'a [u8], &'a [u8], &'a [u8]);
    let pairs = p.y.par_chunks_mut(w * 2).zip(p.u.par_chunks_mut(cw).zip(p.v.par_chunks_mut(cw))).zip(px.par_chunks(w * 2));
    pairs.for_each_init(Option::<Pair<'_>>::default, |previous, ((yr, (ur, vr)), src)| {
        if let Some((last, y, u, v)) = *previous
            && yr.len() == y.len()
            && src == last
        {
            yr.copy_from_slice(y);
            ur.copy_from_slice(u);
            vr.copy_from_slice(v);
            return;
        }
        mean_rows(src, w, w, [&mut *yr, &mut *ur, &mut *vr]);
        *previous = Some((src, yr, ur, vr));
    });
    p
}

/// Write a horizontal run from one or two tightly packed RGBA8 rows into
/// a wider VP9 picture. Keep the four scaled additions in raster order.
/// Supply `w` pixels per input row, a luma stride of at least `w`, and
/// one chroma destination sample for each pair of columns (rounded up).
pub fn mean_rows(src: &[[u8; 4]], w: usize, stride: usize, [yr, ur, vr]: [&mut [u8]; 3]) {
    let colour = |p: &[u8; 4]| [UNIT8[p[0] as usize], UNIT8[p[1] as usize], UNIT8[p[2] as usize]];
    let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    // (limited-range codes are in 16..=240, where adding half and truncating rounds)
    let code = |x: f32| crate::whole(x + 0.5) as u8;
    for (out, row) in yr.chunks_mut(stride).zip(src.chunks_exact(w)) {
        for (y, p) in out.iter_mut().zip(row) {
            *y = code(16.0 + 219.0 * luma(colour(p)));
        }
    }
    let (top, bottom) = src.split_at(w);
    let bottom = if bottom.is_empty() { top } else { bottom };
    for ((a, b), (u, v)) in top.chunks(2).zip(bottom.chunks(2)).zip(ur.iter_mut().zip(vr.iter_mut())) {
        let mut mean = [0f32; 3];
        for p in [a.first(), a.last(), b.first(), b.last()].into_iter().flatten() {
            for (m, c) in mean.iter_mut().zip(colour(p)) {
                *m += c / 4.0;
            }
        }
        let l = luma(mean);
        *u = code(128.0 + 224.0 * ((mean[2] - l) / 1.8556));
        *v = code(128.0 + 224.0 * ((mean[0] - l) / 1.5748));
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
