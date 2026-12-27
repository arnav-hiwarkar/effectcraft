//! Raster images for the compositor.
//!
//! [`Image`] stores premultiplied RGBA in `f32` (values may exceed 1.0 in 32 bpc projects). Every
//! heavy operation is row-parallel with rayon.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod bicubic;
pub mod blur;
pub mod channels3d;
pub mod cuts;
pub mod flow;
pub mod inpaint;
mod over;
pub mod scopes;
pub mod warp;
pub mod yuv;

pub use over::{Bytes, Stored, over as over_pixel, quantize_row};

use effectcraft_color::{BlendMode, blend_pixel};
use rayon::prelude::*;

pub use bicubic::BicubicCrop;
pub use blur::{
    RADIAL_BLUR_SAMPLES, box_blur, box_blur_mask, box_radii, directional_blur, directional_blur_at, directional_blur_region, directional_reach, gaussian_blur,
    gaussian_blur_exact, gaussian_blur_mask, gaussian_blur_unbounded, gaussian_blur_unbounded_at, gaussian_is_exact, radial_blur, radial_blur_spin_degrees,
    radial_blur_zoom_scale,
};
pub use channels3d::AuxChannels;
pub use warp::{Sampling, WarpOpts, accumulate_warp, composite_warp, composite_warp_changed, composite_warp_reference, resample};

pub type Px = [f32; 4];

/// Maximum padded side in pixels — mirrors the project crate's `limits::MAX_SIZE` (30 000;
/// raster sits below it in the layering and may not depend on it, so the two must stay equal).
/// A padded side beyond the largest supported comp side has no render use.
pub const MAX_PADDED_SIDE: u32 = 30_000;

/// Clamp (colour ≤ alpha ≤ 1, NaN → 0) and round half up to `levels` steps (`inv` = 1 / levels):
/// one pixel of an 8/16 bpc buffer. Values are non-negative after the clamp, so the integer
/// conversion rounds like `round()` and vectorises.
#[inline(always)]
pub fn quantize_px(p: &mut Px, levels: f32, inv: f32) {
    *p = quantize_levels(*p, levels, inv).map(|n| n * inv);
}

/// [`quantize_px`]'s steps: the whole number of `levels` each channel rounds to (0..=levels).
#[allow(clippy::manual_clamp)] // max/min map NaN to 0; clamp would keep NaN
#[inline(always)]
pub fn quantize_levels(p: Px, levels: f32, inv: f32) -> [f32; 4] {
    let na = round_half_up(p[3].max(0.0).min(1.0) * levels);
    let a = na * inv;
    let hi = [a, a, a, a];
    let mut n = [0.0, 0.0, 0.0, na];
    for c in 0..3 {
        n[c] = round_half_up(p[c].max(0.0).min(hi[c]) * levels);
    }
    n
}

/// [`quantize_px`] at 8 bpc, as bytes: [`expand_u8`] gives back exactly the pixel
/// [`quantize_px`] writes, so an 8 bpc buffer can be kept in a quarter of the memory.
#[inline(always)]
pub fn quantize_px_u8(p: Px) -> [u8; 4] {
    quantize_levels(p, 255.0, 1.0 / 255.0).map(|n| n as u8)
}

/// The 8 bpc pixel of [`quantize_px_u8`]'s bytes.
#[inline(always)]
pub fn expand_u8(n: [u8; 4]) -> Px {
    n.map(|v| f32::from(v) * (1.0 / 255.0))
}

/// `v` (0..=65 535) rounded half up. The same either way; the fastest on each target: wasm has
/// `floor` in one instruction, x86-64's baseline has not (see [`whole`]).
#[inline(always)]
fn round_half_up(v: f32) -> f32 {
    let v = v + 0.5;
    if cfg!(target_arch = "wasm32") {
        v.floor()
    } else if cfg!(target_arch = "x86_64") {
        let n = (v + WHOLE) - WHOLE;
        n - if n > v { 1.0 } else { 0.0 }
    } else {
        v as u32 as f32
    }
}

/// From here up `f32` holds whole numbers only.
const WHOLE: f32 = 8_388_608.0;

/// `v as u32` for `0 <= v < 2^23`. On x86-64 `as` checks its range one value at a time, which
/// keeps loops from working on several pixels at once. There the sum below leaves the nearest
/// whole number in the low bits, one too many where that was above `v`.
#[inline(always)]
pub fn whole(v: f32) -> u32 {
    if !cfg!(target_arch = "x86_64") {
        return v as u32;
    }
    let near = v + WHOLE;
    (near.to_bits() - WHOLE.to_bits()).wrapping_sub(u32::from(near - WHOLE > v))
}

/// A colour or alpha value as a byte, rounded half up (NaN → 0).
#[allow(clippy::manual_clamp)] // max/min map NaN to 0; clamp would keep NaN
#[inline(always)]
fn byte(v: f32) -> u32 {
    whole(v.max(0.0).min(1.0) * 255.0 + 0.5)
}

#[inline(always)]
fn over_bytes(p: Px, bg: [f32; 3]) -> [u32; 4] {
    let k = 1.0 - p[3].clamp(0.0, 1.0);
    [byte(p[0] + bg[0] * k), byte(p[1] + bg[1] * k), byte(p[2] + bg[2] * k), 255]
}

/// How pixels become 8-bit RGBA.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pack {
    /// Straight alpha ([`Image::to_rgba8`]).
    Straight,
    /// Opaque, over a background colour ([`Image::to_rgba8_over`]).
    Over([f32; 3]),
    /// Colour multiplied by alpha, never above it.
    Premultiplied,
    /// Alpha as an opaque grey.
    Alpha,
}

impl Pack {
    /// Write the bytes of `px` to `out`.
    pub(crate) fn write(self, px: &[Px], out: &mut [u8]) {
        match self {
            Pack::Straight => pack(px, out, |p| {
                let inv = if p[3] > 0.0 { 1.0 / p[3] } else { 0.0 };
                [byte(p[0] * inv), byte(p[1] * inv), byte(p[2] * inv), byte(p[3])]
            }),
            Pack::Over(bg) => pack(px, out, |p| over_bytes(*p, bg)),
            Pack::Premultiplied => pack(px, out, |p| {
                // A NaN alpha maps to transparent black and cannot bound clamp.
                let a = if p[3].is_nan() { 0.0 } else { p[3].clamp(0.0, 1.0) };
                [byte(p[0].max(0.0).min(a)), byte(p[1].max(0.0).min(a)), byte(p[2].max(0.0).min(a)), byte(a)]
            }),
            Pack::Alpha => pack(px, out, |p| {
                let a = byte(p[3]);
                [a, a, a, 255]
            }),
        }
    }
}

impl Pack {
    /// Turn an 8 bpc canvas (premultiplied) into the bytes of its image.
    pub fn convert(self, px: &mut [[u8; 4]]) {
        // An opaque pixel is the same either way.
        let opaque_stays = match self {
            Pack::Straight => true,
            // (it shows no background, but 0 x infinity is not 0)
            Pack::Over(bg) => bg.iter().all(|v| v.is_finite()),
            // Both operations are exact in byte space. Even a translucent band needs
            // neither expansion to floats nor a second quantisation.
            Pack::Premultiplied => {
                for [r, g, b, a] in px {
                    *r = (*r).min(*a);
                    *g = (*g).min(*a);
                    *b = (*b).min(*a);
                }
                return;
            }
            Pack::Alpha => {
                for p in px {
                    *p = [p[3], p[3], p[3], 255];
                }
                return;
            }
        };
        for px in px.chunks_mut(16) {
            if opaque_stays && px.iter().fold(255, |all, p| all & p[3]) == 255 {
                continue;
            }
            let mut float = [[0.0; 4]; 16];
            for (f, p) in float.iter_mut().zip(px.iter()) {
                *f = expand_u8(*p);
            }
            self.write(&float[..px.len()], px.as_flattened_mut());
        }
    }
}

/// Each pixel's bytes from `f`. Four pixels at a time, so their sixteen values are computed and
/// packed together.
#[inline(always)]
fn pack(px: &[Px], out: &mut [u8], f: impl Fn(&Px) -> [u32; 4]) {
    let (blocks, rest) = px.as_chunks::<4>();
    let (block_bytes, rest_bytes) = out.split_at_mut(blocks.len() * 16);
    for (o, block) in block_bytes.as_chunks_mut::<16>().0.iter_mut().zip(blocks) {
        let values = [f(&block[0]), f(&block[1]), f(&block[2]), f(&block[3])];
        for (o, v) in o.iter_mut().zip(values.as_flattened()) {
            *o = *v as u8;
        }
    }
    for (o, p) in rest_bytes.as_chunks_mut::<4>().0.iter_mut().zip(rest) {
        *o = f(p).map(|v| v as u8);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<Px>,
}

impl Image {
    pub fn new(width: u32, height: u32) -> Image {
        Image { width, height, data: vec![[0.0; 4]; width as usize * height as usize] }
    }
    pub fn filled(width: u32, height: u32, px: Px) -> Image {
        Image { width, height, data: vec![px; width as usize * height as usize] }
    }
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
    #[inline]
    pub fn idx(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }
    #[inline]
    pub fn get(&self, x: i64, y: i64) -> Px {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 { [0.0; 4] } else { self.data[y as usize * self.width as usize + x as usize] }
    }
    #[inline]
    pub fn get_clamped(&self, x: i64, y: i64) -> Px {
        let x = x.clamp(0, self.width as i64 - 1);
        let y = y.clamp(0, self.height as i64 - 1);
        self.data[y as usize * self.width as usize + x as usize]
    }
    #[inline]
    pub fn set(&mut self, x: u32, y: u32, px: Px) {
        let i = self.idx(x, y);
        self.data[i] = px;
    }
    pub fn rows_mut(&mut self) -> impl IndexedParallelIterator<Item = (usize, &mut [Px])> {
        let w = self.width.max(1) as usize;
        self.data.par_chunks_mut(w).enumerate()
    }
    /// The bilinear sample whose top-left tap is at `(fx, fy)` before rounding down, when all four
    /// taps are inside the image: most samples of most effects. From 0 up the conversion rounds
    /// down; x86-64's baseline has no instruction for `floor`, which makes each one a call.
    #[inline(always)]
    fn bilinear_inside(&self, fx: f64, fy: f64) -> Option<Px> {
        if !(fx >= 0.0 && fy >= 0.0) {
            return None;
        }
        let (x, y, w) = (fx as usize, fy as usize, self.width as usize);
        if x >= w.saturating_sub(1) || y >= (self.height as usize).saturating_sub(1) {
            return None;
        }
        let i = y * w + x;
        let (top, below) = (self.data.get(i..i + 2)?, self.data.get(i + w..i + w + 2)?);
        Some(warp::bilerp(top[0], top[1], below[0], below[1], (fx - x as f64) as f32, (fy - y as f64) as f32))
    }

    /// Bilinear sample at continuous pixel coordinates (pixel centres at +0.5); transparent outside.
    #[inline]
    pub fn sample_bilinear(&self, x: f64, y: f64) -> Px {
        if !x.is_finite() || !y.is_finite() {
            return [0.0; 4];
        }
        let fx = x - 0.5;
        let fy = y - 0.5;
        if let Some(p) = self.bilinear_inside(fx, fy) {
            return p;
        }
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = (fx - x0) as f32;
        let ty = (fy - y0) as f32;
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.get(x0, y0);
        let b = self.get(x0.saturating_add(1), y0);
        let c = self.get(x0, y0.saturating_add(1));
        let d = self.get(x0.saturating_add(1), y0.saturating_add(1));
        let mut o = [0.0; 4];
        for i in 0..4 {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bot = c[i] + (d[i] - c[i]) * tx;
            o[i] = top + (bot - top) * ty;
        }
        o
    }
    /// Bilinear with edge pixels repeated outside the image.
    #[inline]
    pub fn sample_bilinear_clamped(&self, x: f64, y: f64) -> Px {
        let fx = x - 0.5;
        let fy = y - 0.5;
        if let Some(p) = self.bilinear_inside(fx, fy) {
            return p;
        }
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = (fx - x0) as f32;
        let ty = (fy - y0) as f32;
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.get_clamped(x0, y0);
        let b = self.get_clamped(x0 + 1, y0);
        let c = self.get_clamped(x0, y0 + 1);
        let d = self.get_clamped(x0 + 1, y0 + 1);
        let mut o = [0.0; 4];
        for i in 0..4 {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bot = c[i] + (d[i] - c[i]) * tx;
            o[i] = top + (bot - top) * ty;
        }
        o
    }
    /// Catmull-Rom bicubic sample; transparent outside.
    pub fn sample_bicubic(&self, x: f64, y: f64) -> Px {
        self.bicubic_checked(Self::cubic_taps(x), Self::cubic_taps(y))
    }

    /// First source pixel and four Catmull-Rom weights for one axis.
    fn cubic_taps(center: f64) -> (i64, [f32; 4]) {
        let f = center - 0.5;
        let base = f.floor();
        let t = f - base;
        let t2 = t * t;
        let t3 = t2 * t;
        let weights =
            [(-0.5 * t3 + t2 - 0.5 * t) as f32, (1.5 * t3 - 2.5 * t2 + 1.0) as f32, (-1.5 * t3 + 2.0 * t2 + 0.5 * t) as f32, (0.5 * t3 - 0.5 * t2) as f32];
        (base as i64 - 1, weights)
    }

    fn bicubic_checked(&self, (x, wx): (i64, [f32; 4]), (y, wy): (i64, [f32; 4])) -> Px {
        Self::bicubic_read(wx, wy, |i, j| self.get(x + i as i64, y + j as i64))
    }

    fn bicubic_read(wx: [f32; 4], wy: [f32; 4], read: impl Fn(usize, usize) -> Px) -> Px {
        let mut o = [0.0f32; 4];
        for j in 0..4 {
            for i in 0..4 {
                let p = read(i, j);
                let k = wx[i] * wy[j];
                for c in 0..4 {
                    o[c] += p[c] * k;
                }
            }
        }
        Self::normalize_bicubic(o)
    }

    #[inline]
    fn bicubic_inside(&self, (x, wx): (i64, [f32; 4]), (y, wy): (i64, [f32; 4])) -> Px {
        // Read contiguous rows but keep the scalar sampler's tap order.
        // A separable pass would round the intermediate sums differently.
        let mut o = [0.0; 4];
        for (j, weight) in wy.iter().enumerate() {
            let start = (y as usize + j) * self.width as usize + x as usize;
            let row = &self.data[start..start + 4];
            for i in 0..4 {
                let k = wx[i] * weight;
                for c in 0..4 {
                    o[c] += row[i][c] * k;
                }
            }
        }
        Self::normalize_bicubic(o)
    }

    fn normalize_bicubic(mut o: Px) -> Px {
        // Ringing can push coverage above 1 at a hard edge (body and ring shares resampled
        // apart would then cover more than the pixel). Scale the whole pixel back to full
        // coverage, keeping its straight colour (which may legitimately exceed alpha in HDR);
        // negative ringing clamps to zero as before.
        if o[3] > 1.0 {
            let k = 1.0 / o[3];
            for c in o.iter_mut() {
                *c *= k;
            }
        }
        for c in o.iter_mut() {
            *c = c.max(0.0);
        }
        o
    }
    /// The pad [`Image::padded`] applies for a requested `pad`: clamped so neither output side
    /// exceeds [`MAX_PADDED_SIDE`]. At most `(MAX_PADDED_SIDE - side) / 2`, so
    /// `side + 2 · pad ≤ MAX_PADDED_SIDE` and overflow is unreachable by construction (a side
    /// already past the cap gets pad 0). Callers that track where the pixels went (a buffer
    /// offset) must move by this, not by the requested pad.
    pub fn effective_pad(&self, pad: u32) -> u32 {
        pad.min(MAX_PADDED_SIDE.saturating_sub(self.width) / 2).min(MAX_PADDED_SIDE.saturating_sub(self.height) / 2)
    }
    /// Copy with [`Image::effective_pad`] transparent pixels on every side.
    ///
    /// The clamp keeps the output within the largest image the engine supports (a max-size comp
    /// frame), so an unbounded pad cannot overflow or size a buffer past that. It is not a memory
    /// budget: callers that pad by a derived, possibly large amount bound the area themselves
    /// (`DOF_PAD_BUDGET` in render's `three_d/compose.rs`, `fits()` on the GPU path) or reject an
    /// oversized pad first (`padded_size`); legitimate bounded pads are byte-identical.
    pub fn padded(&self, pad: u32) -> Image {
        let eff = self.effective_pad(pad);
        let mut out = Image::new(self.width + 2 * eff, self.height + 2 * eff);
        let ow = out.width as usize;
        for y in 0..self.height as usize {
            let src = &self.data[y * self.width as usize..(y + 1) * self.width as usize];
            let o = (y + eff as usize) * ow + eff as usize;
            out.data[o..o + self.width as usize].copy_from_slice(src);
        }
        out
    }
    /// Copy the intersection verbatim, leaving any exterior transparent.
    pub fn crop(&self, x: i64, y: i64, w: u32, h: u32) -> Image {
        let axis = |origin: i64, src: u32, dst: u32| {
            let start = origin.clamp(0, i64::from(src)) as u32;
            let pad = origin.saturating_neg().clamp(0, i64::from(dst)) as u32;
            (start as usize, pad as usize, (src - start).min(dst - pad) as usize)
        };
        let (sx, dx, cols) = axis(x, self.width, w);
        let (sy, dy, rows) = axis(y, self.height, h);
        if cols == 0 || rows == 0 {
            return Image::new(w, h);
        }
        let stride = self.width as usize;
        let src = &self.data[sy * stride..(sy + rows) * stride];
        if cols == w as usize && rows == h as usize {
            // Dense matte and adjustment crops need no zero fill.
            let mut data = Vec::with_capacity(cols * rows);
            if cols == stride {
                data.extend_from_slice(src);
            } else {
                for row in src.chunks_exact(stride) {
                    data.extend_from_slice(&row[sx..sx + cols]);
                }
            }
            return Image { width: w, height: h, data };
        }
        let mut out = Image::new(w, h);
        let dst = &mut out.data[dy * w as usize..(dy + rows) * w as usize];
        dst.par_chunks_exact_mut(w as usize).zip(src.par_chunks_exact(stride)).for_each(|(to, from)| {
            to[dx..dx + cols].copy_from_slice(&from[sx..sx + cols]);
        });
        out
    }

    /// Like [`Image::crop`], reusing an owned canvas for a large interior crop.
    /// Limit spare capacity to 25% so small outputs don't pin their full source.
    pub fn into_crop(mut self, x: i64, y: i64, w: u32, h: u32) -> Image {
        let (Ok(sx), Ok(sy)) = (u32::try_from(x), u32::try_from(y)) else { return self.crop(x, y, w, h) };
        if w == 0 || h == 0 || w > self.width.saturating_sub(sx) || h > self.height.saturating_sub(sy) {
            return self.crop(x, y, w, h);
        }
        let len = w as usize * h as usize;
        if self.data.capacity() > len + len / 4 {
            return self.crop(x, y, w, h);
        }
        // Every row moves toward the front. Even when the ranges overlap,
        // no write can reach the next unread source row.
        if w == self.width {
            let start = self.idx(0, sy);
            if start != 0 {
                self.data.copy_within(start..start + len, 0);
            }
        } else {
            for row in 0..h {
                let start = self.idx(sx, sy + row);
                self.data.copy_within(start..start + w as usize, row as usize * w as usize);
            }
        }
        self.data.truncate(len);
        self.width = w;
        self.height = h;
        self
    }

    /// Multiply every pixel (premultiplied) by `k`.
    pub fn scale_alpha(&mut self, k: f32) {
        if (k - 1.0).abs() < 1e-7 {
            return;
        }
        self.data.par_iter_mut().for_each(|p| {
            for c in p.iter_mut() {
                *c *= k;
            }
        });
    }
    /// Multiply each pixel by a coverage value from `mask` (same size).
    pub fn mul_mask(&mut self, mask: &[f32]) {
        self.data.par_iter_mut().zip(mask.par_iter()).for_each(|(p, &m)| {
            for c in p.iter_mut() {
                *c *= m;
            }
        });
    }
    /// Clamp to [0, 1] (8/16 bpc working space).
    pub fn clamp01(&mut self) {
        self.data.par_iter_mut().for_each(|p| {
            for c in p.iter_mut() {
                *c = c.clamp(0.0, 1.0);
            }
            for c in 0..3 {
                p[c] = p[c].min(p[3]);
            }
        });
    }
    /// Quantise to `levels` per channel (simulates 8/16 bpc output).
    pub fn quantize(&mut self, levels: f32) {
        self.data.par_iter_mut().for_each(|p| {
            for c in p.iter_mut() {
                *c = (*c * levels).round() / levels;
            }
        });
    }
    /// Straight-alpha 8-bit RGBA (sRGB-encoded values as stored).
    pub fn to_rgba8(&self) -> Vec<u8> {
        self.packed(Pack::Straight)
    }
    /// Dimensions and straight-alpha bytes sampled from the origin at an integer stride
    /// chosen to fit the longer side within `max_px` (at least one).
    pub fn thumbnail_rgba8(&self, max_px: u32) -> ([u32; 2], Vec<u8>) {
        let step = (self.width.max(self.height) as f32 / max_px.max(1) as f32).ceil().max(1.0) as u32;
        if step == 1 {
            return ([self.width, self.height], self.to_rgba8());
        }
        // Gather first so only the retained pixels need unpremultiplication and rounding.
        let (w, h) = (self.width.div_ceil(step), self.height.div_ceil(step));
        let mut thumb = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                thumb.set(x, y, self.data[self.idx(x * step, y * step)]);
            }
        }
        ([w, h], thumb.to_rgba8())
    }
    /// [`Image::to_rgba8`] with the colour dithered ([`dither_u8`]); alpha is rounded.
    pub fn to_rgba8_dithered(&self) -> Vec<u8> {
        self.map_rgba8(|o, p, x, y| {
            let a = p[3].clamp(0.0, 1.0);
            let inv = if a > 0.0 { 1.0 / p[3] } else { 0.0 };
            for c in 0..3 {
                o[c] = dither_u8(p[c] * inv, x, y);
            }
            o[3] = (a * 255.0 + 0.5) as u8;
        })
    }
    /// [`Pack::Premultiplied`] with the colour dithered ([`dither_u8`]).
    pub fn to_rgba8_premultiplied_dithered(&self) -> Vec<u8> {
        self.map_rgba8(|o, p, x, y| {
            // A NaN alpha maps to transparent black and cannot bound clamp.
            let a = if p[3].is_nan() { 0.0 } else { p[3].clamp(0.0, 1.0) };
            o[3] = (a * 255.0 + 0.5) as u8;
            for c in 0..3 {
                // Dither may round up past the rounded alpha; premultiplied colour never exceeds it.
                o[c] = dither_u8(p[c].clamp(0.0, a), x, y).min(o[3]);
            }
        })
    }
    /// Composite over an opaque background colour and return opaque 8-bit RGBA.
    pub fn to_rgba8_over(&self, bg: [f32; 3]) -> Vec<u8> {
        self.packed(Pack::Over(bg))
    }
    /// [`Image::to_rgba8_over`] with the colour dithered ([`dither_u8`]).
    pub fn to_rgba8_over_dithered(&self, bg: [f32; 3]) -> Vec<u8> {
        self.map_rgba8(|o, p, x, y| *o = dither_over_at(*p, bg, x, y))
    }
    /// 8-bit RGBA, row-parallel.
    pub fn packed(&self, to: Pack) -> Vec<u8> {
        let mut out = vec![0u8; self.data.len() * 4];
        let w = self.width.max(1) as usize;
        out.par_chunks_mut(w * 4).zip(self.data.par_chunks(w)).for_each(|(o, row)| to.write(row, o));
        out
    }
    /// 8-bit RGBA with each pixel written by `f` (given its x and y), row-parallel.
    fn map_rgba8(&self, f: impl Fn(&mut [u8; 4], &Px, u32, u32) + Sync) -> Vec<u8> {
        let mut out = vec![0u8; self.data.len() * 4];
        let w = self.width.max(1) as usize;
        out.par_chunks_mut(w * 4).zip(self.data.par_chunks(w)).enumerate().for_each(|(y, (o, row))| {
            for (x, (o, p)) in o.as_chunks_mut::<4>().0.iter_mut().zip(row).enumerate() {
                f(o, p, x as u32, y as u32);
            }
        });
        out
    }
    /// From straight-alpha 8-bit RGBA. If `rgba` is shorter than `width * height * 4`, the
    /// missing pixels stay transparent; a trailing partial pixel is ignored.
    pub fn from_rgba8(width: u32, height: u32, rgba: &[u8]) -> Image {
        let mut img = Image::new(width, height);
        img.data.par_iter_mut().zip(rgba.par_chunks_exact(4)).for_each(|(p, s)| {
            let a = s[3] as f32 / 255.0;
            *p = [s[0] as f32 / 255.0 * a, s[1] as f32 / 255.0 * a, s[2] as f32 / 255.0 * a, a];
        });
        img
    }
    /// Straight-alpha colour at a pixel.
    pub fn straight(&self, x: i64, y: i64) -> Px {
        let p = self.get(x, y);
        if p[3] > 0.0 { [p[0] / p[3], p[1] / p[3], p[2] / p[3], p[3]] } else { [0.0; 4] }
    }
    /// Map every pixel through `f` on straight colour (keeps alpha).
    pub fn map_straight(&mut self, f: impl Fn([f32; 3]) -> [f32; 3] + Sync) {
        self.data.par_iter_mut().for_each(|p| {
            let a = p[3];
            if a <= 0.0 {
                return;
            }
            let c = f([p[0] / a, p[1] / a, p[2] / a]);
            *p = [c[0] * a, c[1] * a, c[2] * a, a];
        });
    }
    /// Blend `src` (same size) onto self with a mode and opacity.
    pub fn blend_from(&mut self, src: &Image, mode: BlendMode, opacity: f32, seed: u32) {
        self.blend_from_at(src, 0, 0, mode, opacity, seed);
    }

    /// Blend an isolated picture at its canvas origin. Stencils must still cover
    /// the entire canvas because even transparent source pixels affect them.
    pub fn blend_from_at(&mut self, src: &Image, x0: u32, y0: u32, mode: BlendMode, opacity: f32, seed: u32) {
        if src.is_empty() || x0 >= self.width || y0 >= self.height {
            return;
        }
        let (w, sw) = (self.width as usize, src.width as usize);
        let (x0, y0) = (x0 as usize, y0 as usize);
        self.data[y0 * w..].par_chunks_mut(w).zip(src.data.par_chunks(sw)).enumerate().for_each(|(j, (d, s))| {
            Self::blend_span(&mut d[x0..], s, (x0, y0 + j), mode, opacity, seed);
        });
    }

    fn blend_span(d: &mut [Px], s: &[Px], (x0, y): (usize, usize), mode: BlendMode, opacity: f32, seed: u32) {
        for (i, (dst, &sample)) in d.iter_mut().zip(s).enumerate() {
            let mut sp = sample;
            if sp[3] <= 0.0 && !mode.is_stencil() {
                continue;
            }
            for c in sp.iter_mut() {
                *c *= opacity;
            }
            let n = if matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve) { hash_noise((x0 + i) as u32, y as u32, seed) } else { 0.5 };
            *dst = blend_pixel(mode, *dst, sp, n);
        }
    }
    /// The rectangle `[x0, y0, x1, y1]` outside which every channel of this image is zero (NaN is not). An
    /// opaque picture is known by its edges.
    pub fn drawn_rect(&self) -> [u32; 4] {
        let w = self.width.max(1) as usize;
        let drawn = |p: &Px| p.iter().any(|v| *v != 0.0);
        let mut rows = self.data.chunks_exact(w);
        let Some(top) = rows.position(|row| row.iter().any(drawn)) else { return [0; 4] };
        let bottom = rows.rposition(|row| row.iter().any(drawn)).map_or(top + 1, |last| top + last + 2);
        let (mut left, mut right) = (w, 0);
        for row in self.data.chunks_exact(w).take(bottom).skip(top) {
            left = row[..left].iter().position(drawn).unwrap_or(left);
            right += row[right..].iter().rposition(drawn).map_or(0, |last| last + 1);
            if left == 0 && right == w {
                break;
            }
        }
        [left, top, right, bottom].map(|v| v as u32)
    }

    /// Bounding box of non-transparent pixels (x0, y0, x1, y1), None if empty.
    pub fn alpha_bounds(&self) -> Option<(u32, u32, u32, u32)> {
        let w = self.width as usize;
        let mut b: Option<(u32, u32, u32, u32)> = None;
        for (y, row) in self.data.chunks(w.max(1)).enumerate() {
            if let Some(first) = row.iter().position(|p| p[3] > 1e-6) {
                let last = row.iter().rposition(|p| p[3] > 1e-6).unwrap_or(first);
                let (y, f, l) = (y as u32, first as u32, last as u32 + 1);
                b = Some(match b {
                    None => (f, y, l, y + 1),
                    Some((x0, y0, x1, _)) => (x0.min(f), y0, x1.max(l), y + 1),
                });
            }
        }
        b
    }
}

/// Deterministic per-pixel noise in 0..1.
#[inline]
pub fn hash_noise(x: u32, y: u32, seed: u32) -> f32 {
    let mut h = x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0x00ff_ffff) as f32 / 16_777_216.0
}

/// Seed of the output dither: fixed, so a frame converts to the same bytes every time.
const DITHER_SEED: u32 = 0x5bd1_e995;

/// A colour value in 0..1 as an 8-bit code, dithered by pixel position (#2022): the value is
/// scaled to 0..255 and rounded up or down against a per-pixel hash threshold, so the codes of
/// a smooth gradient average to the gradient instead of stepping in bands. A value already on
/// an 8-bit code (anything rendered at 8 bpc) comes out unchanged. Deterministic: depends only
/// on the value and the pixel position, never on a clock or a global generator.
#[inline]
pub fn dither_u8(v: f32, x: u32, y: u32) -> u8 {
    dither_code(v, hash_noise(x, y, DITHER_SEED))
}

#[inline]
fn dither_code(v: f32, noise: f32) -> u8 {
    let s = v.clamp(0.0, 1.0) * 255.0;
    // The threshold stays inside (1e-4, 1 - 1e-4) so float error on an exact code can't flip it.
    let t = noise * (1.0 - 2e-4) + 1e-4;
    (s + t).floor() as u8
}

#[inline]
fn dither_over(p: Px, bg: [f32; 3], noise: f32) -> [u8; 4] {
    let k = 1.0 - p[3].clamp(0.0, 1.0);
    let code = |c: usize| dither_code(p[c] + bg[c] * k, noise);
    [code(0), code(1), code(2), 255]
}

/// One pixel of [`Image::to_rgba8_over_dithered`] at its original canvas coordinates.
#[inline]
pub fn dither_over_at(p: Px, bg: [f32; 3], x: u32, y: u32) -> [u8; 4] {
    dither_over(p, bg, hash_noise(x, y, DITHER_SEED))
}

/// Every channel rounds monotonically in the noise, which lies in [0, 1].
/// Equality at both ends proves coordinate independence after compositing.
pub fn uniform_dither_over(p: Px, bg: [f32; 3]) -> bool {
    dither_over(p, bg, 0.0) == dither_over(p, bg, 1.0)
}

/// A single-channel coverage mask.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mask {
    pub width: u32,
    pub height: u32,
    pub data: Vec<f32>,
}

impl Mask {
    pub fn new(width: u32, height: u32, v: f32) -> Mask {
        Mask { width, height, data: vec![v; width as usize * height as usize] }
    }
    pub fn to_image(&self) -> Image {
        Image { width: self.width, height: self.height, data: self.data.iter().map(|&a| [a, a, a, a]).collect() }
    }
    pub fn from_alpha(img: &Image) -> Mask {
        Mask { width: img.width, height: img.height, data: img.data.iter().map(|p| p[3]).collect() }
    }
}

#[cfg(test)]
mod tests {
    /// Every value the 8 and 16 bpc conversions can round, against the plain cast.
    #[test]
    fn whole_numbers_are_the_same_as_a_cast() {
        let mut v = 0.0f32;
        while v < 65_536.0 {
            assert_eq!(super::whole(v), v as u32, "{v}");
            // (rounding comes with half a unit added, so values below that are only sampled)
            v = f32::from_bits(v.to_bits() + if v < 0.5 { 9_973 } else { 1 });
        }
        for n in 0..=65_535u32 {
            let half = n as f32 + 0.5;
            for v in [half.next_down(), half, half.next_up()] {
                assert_eq!(super::round_half_up(v), (v + 0.5).floor(), "{v}");
            }
        }
    }

    use super::*;

    #[test]
    fn crop_keeps_pixel_bits_and_transparent_padding_on_each_side() {
        let mut img = Image::new(7, 5);
        for (i, pixel) in img.data.iter_mut().enumerate() {
            *pixel = [i as f32 - 1.0, -0.0, f32::from_bits(0x7fc00003), (i % 3) as f32 * 0.5];
        }
        for (x, y, w, h) in [(0, 1, 7, 3), (3, 1, 3, 4), (-2, 3, 11, 3), (5, -1, 4, 8), (i64::MAX, i64::MIN, 3, 2), (1, 1, 0, 3), (0, 0, 5, 0)] {
            let result = img.crop(x, y, w, h);
            assert_eq!((result.width, result.height), (w, h));
            for j in 0..h {
                for i in 0..w {
                    let expected = img.get(x.saturating_add(i64::from(i)), y.saturating_add(i64::from(j)));
                    assert_eq!(result.data[result.idx(i, j)].map(f32::to_bits), expected.map(f32::to_bits));
                }
            }
        }
    }

    #[test]
    fn signed_crop_intersections_match_individual_samples() {
        let mut source = Image::new(9, 7);
        for (i, px) in source.data.iter_mut().enumerate() {
            *px = [i as f32, -1.0, 2.0, 0.5];
        }
        for (x, y, w, h) in [(i64::MIN, 1, 5, 2), (1, i64::MAX, 2, 5), (-3, 2, 15, 7), (1, -3, 4, 4), (3, 0, 0, 4), (0, 7, 9, 0), (0, 1, 9, 6), (1, 0, 8, 7)] {
            let borrowed = source.crop(x, y, w, h);
            let owned = source.clone().into_crop(x, y, w, h);
            assert_eq!(owned, borrowed);
            for row in 0..h {
                for col in 0..w {
                    let expected = source.get(x.saturating_add(i64::from(col)), y.saturating_add(i64::from(row)));
                    assert_eq!(owned.data[owned.idx(col, row)], expected);
                }
            }
        }
    }

    #[test]
    fn canvas_matte_and_premultiplied_cover_every_alpha() {
        let canvas: Vec<_> = (0..=255u8).map(|a| [255 - a, a / 2, 255, a]).collect();
        for to in [Pack::Alpha, Pack::Premultiplied] {
            let mut bytes = canvas.clone();
            to.convert(&mut bytes);
            for ([r, g, _, a], pixel) in canvas.iter().copied().zip(bytes) {
                let expected = if to == Pack::Alpha { [a, a, a, 255] } else { [r.min(a), g, a, a] };
                assert_eq!(pixel, expected);
            }
        }
    }

    #[test]
    fn thumbnail_matches_sampling_straight_alpha_bytes() {
        let mut img = Image::new(5, 7);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [i as f32 / 80.0, 0.25, 1.5, 0.5];
        }
        img.set(0, 0, [1.0, 0.0, 0.0, 0.0]);
        img.set(4, 6, [0.75, -0.5, 2.0, 1.5]);
        let full = img.to_rgba8();
        let (size, bytes) = img.thumbnail_rgba8(4);
        assert_eq!(size, [3, 4]);
        let expected: Vec<_> =
            full.as_chunks::<{ 5 * 4 }>().0.iter().step_by(2).flat_map(|row| row.as_chunks::<4>().0.iter().step_by(2).flatten().copied()).collect();
        assert_eq!(bytes, expected);
        assert_eq!(img.thumbnail_rgba8(7), ([5, 7], full));
        assert_eq!(img.thumbnail_rgba8(0), ([1, 1], bytes[..4].to_vec()));
    }

    /// Pixels kept as `quantize_px_u8` bytes expand to the 8 bpc pixel `quantize_px` writes, bit
    /// for bit: every level, exact halves, out-of-range, negative, NaN and premultiplied colour
    /// brighter than its alpha.
    #[test]
    fn u8_levels_expand_to_the_quantised_pixel() {
        let mut values: Vec<f32> = (0..=255 * 4).map(|i| i as f32 / (255.0 * 4.0)).collect();
        values.extend([-0.0, -1.0, 1.0, 1.5, f32::NAN, f32::INFINITY, 0.5 / 255.0, 254.5 / 255.0]);
        for &a in &[1.0, 0.5, 0.2, 0.0, 2.0, f32::NAN] {
            for &v in &values {
                let p = [v, 1.0 - v, v * 0.5, a];
                let mut want = p;
                quantize_px(&mut want, 255.0, 1.0 / 255.0);
                assert_eq!(expand_u8(quantize_px_u8(p)).map(f32::to_bits), want.map(f32::to_bits), "{p:?}");
            }
        }
    }

    #[test]
    fn dither_keeps_exact_codes_and_averages_the_rest() {
        // A value on an 8-bit code is that code at every position.
        for code in 0..=255u32 {
            let v = code as f32 / 255.0;
            for (x, y) in [(0, 0), (1, 0), (17, 3), (1919, 1079), (4095, 4095)] {
                assert_eq!(dither_u8(v, x, y) as u32, code, "code {code} at ({x}, {y})");
            }
        }
        // Out-of-range and NaN values saturate instead of wrapping.
        assert_eq!((dither_u8(-3.0, 5, 5), dither_u8(7.0, 5, 5), dither_u8(f32::NAN, 5, 5)), (0, 255, 0));
        // A value between two codes lands on both, in proportion: the mean over a block is the value.
        let v = (100.0 + 0.3) / 255.0;
        let n = 64u32;
        let sum: u32 = (0..n * n).map(|i| dither_u8(v, i % n, i / n) as u32).sum();
        let mean = sum as f32 / (n * n) as f32;
        assert!((mean - 100.3).abs() < 0.03, "{mean}");
        // Deterministic.
        assert_eq!(dither_u8(v, 9, 4), dither_u8(v, 9, 4));
    }

    #[test]
    fn dithered_conversions_match_the_plain_ones_on_exact_codes() {
        let src: Vec<u8> = vec![255, 128, 0, 255, 10, 20, 30, 255, 0, 0, 0, 255, 1, 2, 3, 255];
        let img = Image::from_rgba8(2, 2, &src);
        assert_eq!(img.to_rgba8_dithered(), img.to_rgba8());
        assert_eq!(img.to_rgba8_over_dithered([0.0; 3]), img.to_rgba8_over([0.0; 3]));
    }

    #[test]
    fn from_rgba8_ignores_a_truncated_trailing_pixel() {
        let img = Image::from_rgba8(1, 1, &[255, 0]);
        assert_eq!(img.get(0, 0), [0.0; 4]);
        let img = Image::from_rgba8(2, 1, &[255, 255, 255, 255, 9, 9]);
        assert_eq!(img.get(0, 0), [1.0; 4]);
        assert_eq!(img.get(1, 0), [0.0; 4]);
    }

    #[test]
    fn rgba8_roundtrip() {
        let src: Vec<u8> = vec![255, 128, 0, 255, 10, 20, 30, 128, 0, 0, 0, 0, 1, 2, 3, 4];
        let img = Image::from_rgba8(2, 2, &src);
        let back = img.to_rgba8();
        for (a, b) in src.chunks(4).zip(back.chunks(4)) {
            if a[3] >= 128 {
                assert!(a.iter().zip(b).all(|(x, y)| (*x as i32 - *y as i32).abs() <= 1), "{a:?} {b:?}");
            } else {
                assert!((a[3] as i32 - b[3] as i32).abs() <= 1);
            }
        }
    }

    #[test]
    fn odd_crops_preserve_hidden_channels_and_clip_saturated_origins() {
        let mut img = Image::new(7, 5);
        for (i, px) in img.data.iter_mut().enumerate() {
            *px = [i as f32, -0.0, f32::NAN, (i % 2) as f32];
        }
        for (x, y) in [(1, 1), (-3, -2), (5, 3), (-1, 4), (i64::MAX, 0), (0, i64::MAX - 1), (i64::MIN, i64::MIN)] {
            let out = img.crop(x, y, 5, 3);
            for j in 0..3 {
                for i in 0..5 {
                    let (u, v) = (i128::from(x) + i128::from(i), i128::from(y) + i128::from(j));
                    let expected = if (0..7).contains(&u) && (0..5).contains(&v) { img.get(u as i64, v as i64) } else { [0.0; 4] };
                    assert_eq!(out.get(i, j).map(f32::to_bits), expected.map(f32::to_bits), "origin {x},{y} pixel {i},{j}");
                }
            }
        }
        assert!(img.crop(0, 0, 0, 3).is_empty());
        assert_eq!(Image::new(0, 0).crop(-1, 1, 5, 3), Image::new(5, 3));
    }

    #[test]
    fn bilinear_inside_the_image_matches_the_general_sample() {
        let mut img = Image::new(7, 5);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = hash_noise(i as u32, 1, 2);
            *p = [v * 3.0 - 1.0, v * 0.5, -v, v];
        }
        // The same picture inside a transparent margin and one of repeated edges: the general
        // way reads those where the image ends.
        let around = |edge: bool, x: f64, y: f64| {
            let (fx, fy) = (x - 0.5, y - 0.5);
            let (x0, y0) = (fx.floor(), fy.floor());
            let at = |dx: i64, dy: i64| {
                let (x, y) = (x0 as i64 + dx, y0 as i64 + dy);
                if edge { img.get_clamped(x, y) } else { img.get(x, y) }
            };
            warp::bilerp(at(0, 0), at(1, 0), at(0, 1), at(1, 1), (fx - x0) as f32, (fy - y0) as f32)
        };
        for j in -20..90 {
            for i in -20..110 {
                let (x, y) = (f64::from(i) * 0.0731, f64::from(j) * 0.0667);
                assert_eq!(img.sample_bilinear(x, y), around(false, x, y), "{x}, {y}");
                assert_eq!(img.sample_bilinear_clamped(x, y), around(true, x, y), "clamped {x}, {y}");
            }
        }
    }

    #[test]
    fn bilinear_at_centres_is_exact() {
        let mut img = Image::new(3, 3);
        img.set(1, 1, [0.5, 0.25, 0.125, 1.0]);
        assert_eq!(img.sample_bilinear(1.5, 1.5), [0.5, 0.25, 0.125, 1.0]);
        let half = img.sample_bilinear(2.0, 1.5);
        assert!((half[3] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn alpha_bounds_found() {
        let mut img = Image::new(10, 10);
        img.set(3, 4, [1.0; 4]);
        img.set(6, 7, [1.0; 4]);
        assert_eq!(img.alpha_bounds(), Some((3, 4, 7, 8)));
    }

    #[test]
    fn noise_in_range() {
        for i in 0..1000 {
            let n = hash_noise(i, i * 7, 3);
            assert!((0.0..1.0).contains(&n));
        }
    }

    #[test]
    fn padded_bounds_hostile_pad_at_the_api() {
        // Fail-before (#2092 class): before the clamp, a caller passing a hostile pad sized an
        // oversized buffer here — the very OOM this guard exists to stop, now caught in padded().
        // (Wide-flat source so the clamped-to-cap output stays a test-sized allocation.)
        let mut img = Image::new(29_990, 2);
        img.set(29_989, 1, [1.0, 0.0, 0.0, 1.0]);
        let out = img.padded(u32::MAX);
        // Width binds first: eff = (MAX_PADDED_SIDE - 29 990) / 2 = 5.
        assert_eq!((out.width, out.height), (MAX_PADDED_SIDE, 12));
        // The source lands intact at the clamped offset, not the requested one.
        assert_eq!(out.get(29_994, 6), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(out.get(0, 0), [0.0; 4]); // clamped pad region stays transparent
    }

    #[test]
    fn padded_leaves_legit_pads_untouched() {
        // Anti-over-clamp: an ordinary pad must round exactly, byte for byte.
        let mut img = Image::new(8, 6);
        img.set(3, 2, [1.0, 0.0, 0.0, 1.0]);
        let out = img.padded(4);
        assert_eq!((out.width, out.height), (16, 14));
        assert_eq!(out.get(7, 6), [1.0, 0.0, 0.0, 1.0]); // (3+4, 2+4)
    }
}
