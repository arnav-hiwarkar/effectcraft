//! Normal blending of rows of premultiplied pixels, on float canvases and on byte canvases.
//!
//! An 8 bpc canvas is rounded to whole steps of 1/255 after every layer, so a byte for each value
//! holds it exactly. A layer rounded that way too is blended in whole numbers: see [`over_bytes`].

use rayon::prelude::*;

use crate::wide::wide;
use crate::{Image, Px, expand_u8, quantize_px_u8, round_half_up, whole};

/// What a canvas is made of.
pub(crate) trait Dot: Copy + Send + Sync {
    fn px(self) -> Px;
    /// Four pixels, by channel.
    fn load(p: &[Self; 4]) -> [[f32; 4]; 4];
    /// `p` rounded to `levels` (and one over them); bytes are always rounded to their own.
    fn of(p: Px, levels: Option<(f32, f32)>) -> Self;
    /// Four of [`Dot::of`], `p` by channel: only those of the pixels where `alpha` is not clear.
    fn put(to: &mut [Self; 4], p: &[[f32; 4]; 4], alpha: &[f32; 4], levels: Option<(f32, f32)>);
    /// The bytes, if it is made of them.
    fn bytes(row: &mut [Self]) -> Option<&mut [[u8; 4]]>;
}

impl Dot for Px {
    #[inline(always)]
    fn load(p: &[Px; 4]) -> [[f32; 4]; 4] {
        channels(p)
    }
    #[inline(always)]
    fn px(self) -> Px {
        self
    }
    #[inline(always)]
    fn of(mut p: Px, levels: Option<(f32, f32)>) -> Px {
        if let Some((l, inv)) = levels {
            crate::quantize_px(&mut p, l, inv);
        }
        p
    }
    #[inline(always)]
    fn put(to: &mut [Px; 4], p: &[[f32; 4]; 4], alpha: &[f32; 4], levels: Option<(f32, f32)>) {
        let p = match levels {
            Some((l, inv)) => steps(p, l, inv).map(|c| c.map(|n| n * inv)),
            None => *p,
        };
        let old = channels(to);
        let new: [[f32; 4]; 4] = std::array::from_fn(|c| std::array::from_fn(|i| if alpha[i] <= 0.0 { old[c][i] } else { p[c][i] }));
        *to = channels(&new);
    }
    fn bytes(_: &mut [Px]) -> Option<&mut [[u8; 4]]> {
        None
    }
}

impl Dot for [u8; 4] {
    #[inline(always)]
    fn load(p: &[[u8; 4]; 4]) -> [[f32; 4]; 4] {
        // (signed: x86-64's baseline converts those four at a time)
        let p = p.map(u32::from_le_bytes);
        [0, 8, 16, 24].map(|c| p.map(|p| (p >> c & 255) as i32 as f32 * (1.0 / 255.0)))
    }
    #[inline(always)]
    fn px(self) -> Px {
        expand_u8(self)
    }
    #[inline(always)]
    fn of(p: Px, _: Option<(f32, f32)>) -> [u8; 4] {
        quantize_px_u8(p)
    }
    #[inline(always)]
    fn put(to: &mut [[u8; 4]; 4], p: &[[f32; 4]; 4], alpha: &[f32; 4], _: Option<(f32, f32)>) {
        let n = steps(p, 255.0, 1.0 / 255.0).map(|c| c.map(whole));
        for (i, to) in to.iter_mut().enumerate() {
            let new = n[0][i] | n[1][i] << 8 | n[2][i] << 16 | n[3][i] << 24;
            *to = if alpha[i] <= 0.0 { *to } else { new.to_le_bytes() };
        }
    }
    fn bytes(row: &mut [[u8; 4]]) -> Option<&mut [[u8; 4]]> {
        Some(row)
    }
}

/// [`crate::quantize_levels`] of four pixels, by channel. Comparisons take one instruction for four
/// values where `f32::max` and `min` take several (they also mind a NaN on the other side).
#[inline(always)]
fn steps(p: &[[f32; 4]; 4], levels: f32, inv: f32) -> [[f32; 4]; 4] {
    // (NaN → 0)
    let positive = |v: f32| if v > 0.0 { v } else { 0.0 };
    let below = |v: f32, hi: f32| if v < hi { v } else { hi };
    let na = p[3].map(|v| round_half_up(below(positive(v), 1.0) * levels));
    let a = na.map(|n| n * inv);
    let colour = |c: &[f32; 4]| -> [f32; 4] { std::array::from_fn(|i| round_half_up(below(positive(c[i]), a[i]) * levels)) };
    [colour(&p[0]), colour(&p[1]), colour(&p[2]), na]
}

/// Four pixels by channel, or four channels by pixel.
#[inline(always)]
fn channels(p: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let [a, b, c, d] = *p;
    // (in the two steps that take one instruction each for four values)
    let (ac, bd) = ([a[0], c[0], a[1], c[1]], [b[0], d[0], b[1], d[1]]);
    let (ac2, bd2) = ([a[2], c[2], a[3], c[3]], [b[2], d[2], b[3], d[3]]);
    [[ac[0], bd[0], ac[1], bd[1]], [ac[2], bd[2], ac[3], bd[3]], [ac2[0], bd2[0], ac2[1], bd2[1]], [ac2[2], bd2[2], ac2[3], bd2[3]]]
}

/// Normal blending of one pixel.
#[inline(always)]
pub(crate) fn over(d: Px, s: Px) -> Px {
    let k = 1.0 - s[3];
    [s[0] + d[0] * k, s[1] + d[1] * k, s[2] + d[2] * k, s[3] + d[3] * k]
}

/// Draw the visible pixels of `src`, faded to `opacity`, over `row` and round them.
#[inline(always)]
pub(crate) fn over_row<D: Dot>(row: &mut [D], src: &[Px], opacity: f32, levels: Option<(f32, f32)>) {
    // (looking for clear ones among each four would keep the compiler from working on them together)
    for (d, s) in row.chunks_mut(16).zip(src.chunks(16)).filter(|(_, s)| !s.iter().all(is_clear)) {
        if opacity < 1.0 {
            over_part::<D, true>(d, s, opacity, levels);
        } else {
            over_part::<D, false>(d, s, opacity, levels);
        }
    }
}

/// (not inlined, for the same reason)
#[inline(never)]
fn over_part<D: Dot, const FADE: bool>(row: &mut [D], src: &[Px], opacity: f32, levels: Option<(f32, f32)>) {
    wide(
        #[inline(always)]
        || over_loops::<D, FADE>(row, src, opacity, levels),
    )
}

#[inline(always)]
fn over_loops<D: Dot, const FADE: bool>(row: &mut [D], src: &[Px], opacity: f32, levels: Option<(f32, f32)>) {
    let (blocks, rest) = row.as_chunks_mut::<4>();
    let (src_blocks, src_rest) = src.as_chunks::<4>();
    for (d, s) in blocks.iter_mut().zip(src_blocks) {
        let below = D::load(d);
        let mut s = channels(s);
        let alpha = s[3];
        if FADE {
            s = s.map(|c| c.map(|v| v * opacity));
        }
        let k = s[3].map(|a| 1.0 - a);
        let new: [[f32; 4]; 4] = std::array::from_fn(|c| std::array::from_fn(|i| s[c][i] + below[c][i] * k[i]));
        D::put(d, &new, &alpha, levels);
    }
    for (d, s) in rest.iter_mut().zip(src_rest).filter(|(_, s)| !is_clear(s)) {
        *d = D::of(over(d.px(), faded(*s, opacity)), levels);
    }
}

/// [`crate::quantize_px`] of each pixel of `row`. Runs of all-zero ones (+0.0 in every channel) round
/// to themselves and are left alone: thin shapes, precomps and glows are mostly empty.
pub fn quantize_row(row: &mut [Px], levels: f32) {
    for part in row.chunks_mut(16) {
        if part.as_flattened().iter().fold(0, |a, v| a | v.to_bits()) != 0 {
            quantize_part(part, levels);
        }
    }
}

/// (not inlined, as [`over_part`])
#[inline(never)]
fn quantize_part(row: &mut [Px], levels: f32) {
    wide(
        #[inline(always)]
        || quantize_loops(row, levels),
    )
}

#[inline(always)]
fn quantize_loops(row: &mut [Px], levels: f32) {
    let inv = 1.0 / levels;
    let (blocks, rest) = row.as_chunks_mut::<4>();
    for p in blocks {
        *p = channels(&steps(&channels(p), levels, inv).map(|c| c.map(|n| n * inv)));
    }
    for p in rest {
        crate::quantize_px(p, levels, inv);
    }
}

/// Whether a pixel is kept as floats or in bytes, a row of a canvas gives and takes [`Px`].
pub trait Stored: Copy + Send + Sync {
    fn read(row: &[Self], to: &mut Vec<Px>);
    /// Rounded to `levels`; bytes are always rounded to their own.
    fn write(row: &mut [Self], px: &[Px], levels: Option<f32>);
    /// Bit for bit.
    fn same(self, other: Self) -> bool;
}

impl Stored for Px {
    fn read(row: &[Px], to: &mut Vec<Px>) {
        to.extend_from_slice(row);
    }
    fn write(row: &mut [Px], px: &[Px], levels: Option<f32>) {
        row.copy_from_slice(px);
        if let Some(levels) = levels {
            quantize_row(row, levels);
        }
    }
    #[inline(always)]
    fn same(self, other: Px) -> bool {
        self.map(f32::to_bits) == other.map(f32::to_bits)
    }
}

impl Stored for [u8; 4] {
    fn read(row: &[[u8; 4]], to: &mut Vec<Px>) {
        to.extend(row.iter().map(|p| expand_u8(*p)));
    }
    fn write(row: &mut [[u8; 4]], px: &[Px], _: Option<f32>) {
        let (blocks, rest) = row.as_chunks_mut::<4>();
        let (from, from_rest) = px.as_chunks::<4>();
        for (to, p) in blocks.iter_mut().zip(from) {
            Dot::put(to, &channels(p), &[1.0; 4], None);
        }
        for (to, p) in rest.iter_mut().zip(from_rest) {
            *to = quantize_px_u8(*p);
        }
    }
    #[inline(always)]
    fn same(self, other: [u8; 4]) -> bool {
        self == other
    }
}

/// (a NaN alpha is drawn)
#[inline(always)]
pub(crate) fn is_clear(p: &Px) -> bool {
    p[3] <= 0.0
}

#[inline(always)]
pub(crate) fn faded(p: Px, opacity: f32) -> Px {
    if opacity < 1.0 { p.map(|v| v * opacity) } else { p }
}

/// Pixels that [`Bytes`] says at once whether it holds them.
pub(crate) const BLOCK: usize = 32;

/// An image rounded to bytes, to blend over a byte canvas.
#[derive(Clone, Debug)]
pub struct Bytes {
    pub(crate) width: u32,
    pub(crate) px: Vec<[u8; 4]>,
    /// For each [`BLOCK`] of a row: do its bytes draw what the pixels do?
    pub(crate) same: Vec<bool>,
}

impl Bytes {
    /// `None`: too many of its pixels are not whole steps to gain by it.
    pub fn new(img: &Image) -> Option<Bytes> {
        let w = img.width as usize;
        if img.is_empty() {
            return None;
        }
        let mut px = vec![[0u8; 4]; img.data.len()];
        let mut same = vec![false; w.div_ceil(BLOCK) * img.height as usize];
        px.par_chunks_mut(w).zip(img.data.par_chunks(w)).zip(same.par_chunks_mut(w.div_ceil(BLOCK))).for_each(|((to, from), same)| {
            for ((to, from), same) in to.chunks_mut(BLOCK).zip(from.chunks(BLOCK)).zip(same) {
                let (blocks, rest) = to.as_chunks_mut::<4>();
                let (from_blocks, from_rest) = from.as_chunks::<4>();
                let mut differ = false;
                for (to, from) in blocks.iter_mut().zip(from_blocks) {
                    let p = channels(from);
                    <[u8; 4]>::put(to, &p, &[1.0; 4], None);
                    let rounded = channels(&to.map(expand_u8));
                    for i in 0..4 {
                        // An opaque pixel leaves nothing of the one below, so rounding it is
                        // rounding the blend.
                        let near = (p[0][i] == rounded[0][i]) & (p[1][i] == rounded[1][i]) & (p[2][i] == rounded[2][i]) & (p[3][i] == rounded[3][i]);
                        differ |= !(near | (p[3][i] == 1.0) | (p[3][i] <= 0.0));
                    }
                }
                for (to, p) in rest.iter_mut().zip(from_rest) {
                    *to = quantize_px_u8(*p);
                    differ |= !(expand_u8(*to) == *p || p[3] == 1.0 || is_clear(p));
                }
                *same = !differ;
            }
        });
        let not = same.iter().filter(|same| !**same).count();
        (not <= same.len() / 2).then_some(Bytes { width: img.width, px, same })
    }

    pub fn size(&self) -> usize {
        self.px.len() * 4 + self.same.len()
    }
}

/// `src` over `row`, both whole steps of 1/255, as [`over_row`] rounds it. The part of the canvas
/// that shows, `d * (255 - a) / 255` steps, is never halfway between two of them (255 is odd), and
/// nearest to halfway it is 1/510 off, far more than a float's error. So it rounds the same here.
pub(crate) fn over_bytes(row: &mut [[u8; 4]], src: &[[u8; 4]]) {
    wide(
        #[inline(always)]
        || over_bytes_loops(row, src),
    )
}

#[inline(always)]
fn over_bytes_loops(row: &mut [[u8; 4]], src: &[[u8; 4]]) {
    const N: usize = 16;
    let (blocks, rest) = row.as_chunks_mut::<N>();
    let (src_blocks, src_rest) = src.as_chunks::<N>();
    for (d, s) in blocks.iter_mut().zip(src_blocks) {
        let alpha = |p: [u8; 4]| u32::from_le_bytes(p) >> 24;
        let (any, all) = s.iter().fold((0, 255), |(any, all), p| (any | alpha(*p), all & alpha(*p)));
        if all == 255 {
            *d = *s;
        } else if any != 0 {
            // How much shows of each pixel below, once for each channel.
            let show = s.map(|p| {
                let k = 255 - alpha(p);
                let k = k | k << 8;
                k | k << 16
            });
            let show = show.map(u32::to_le_bytes);
            for ((d, s), k) in d.as_flattened_mut().iter_mut().zip(s.as_flattened()).zip(show.as_flattened()) {
                *d = shown(*d, *k).wrapping_add(*s);
            }
        }
    }
    for (d, s) in rest.iter_mut().zip(src_rest) {
        *d = std::array::from_fn(|c| shown(d[c], 255 - s[3]).wrapping_add(s[c]));
    }
}

/// `d * k / 255`, rounded.
#[inline(always)]
fn shown(d: u8, k: u8) -> u8 {
    let v = u16::from(d) * u16::from(k) + 128;
    ((v + (v >> 8)) >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every alpha with every canvas value, and layer values from none to all of the alpha.
    #[test]
    fn whole_numbers_round_as_floats_do() {
        for a in 0..=255u8 {
            let part = |n: u16| (u16::from(a) * n / 5) as u8;
            for s in (0..=5).map(part) {
                let below: Vec<[u8; 4]> = (0..=255).map(|d| [d, d / 2, 0, d]).chain((0..=255).map(|d| [d, 255 - d, d / 3, 255])).collect();
                let src = vec![[s, a, a / 2, a]; below.len()];
                let (mut got, mut lanes) = (below.clone(), below.clone());
                over_bytes(&mut got, &src);
                let float: Vec<Px> = src.iter().map(|p| expand_u8(*p)).collect();
                over_row(&mut lanes, &float, 1.0, None);
                for (i, d) in below.iter().enumerate() {
                    let want = if a == 0 { *d } else { quantize_px_u8(over(expand_u8(*d), float[i])) };
                    assert_eq!((got[i], lanes[i]), (want, want), "{:?} over {d:?}", src[i]);
                }
            }
        }
    }

    /// Four pixels at a time come out as one at a time does, odd values included.
    #[test]
    fn lanes_match_single_pixels() {
        let odd = [0.0, -0.0, 0.25, 1.0, 1.5, -0.3, f32::NAN, f32::INFINITY, 0.501_960_8, 1e-9];
        let px = |i: usize| -> Px { [odd[i % 10], odd[(i / 3) % 10], odd[(i / 7) % 10], odd[(i * 7 + i / 10) % 10]] };
        let src: Vec<Px> = (0..203).map(px).collect();
        let canvas: Vec<Px> = (0..203).map(|i| px(i * 31 + 5)).collect();
        let bits = |v: &[Px]| v.iter().map(|p| p.map(|v| if v.is_nan() { 0 } else { v.to_bits() })).collect::<Vec<_>>();
        for levels in [None, Some((255.0, 1.0 / 255.0)), Some((32_768.0, 1.0 / 32_768.0))] {
            for opacity in [1.0, 0.37] {
                let (mut got, mut want) = (canvas.clone(), canvas.clone());
                over_row(&mut got, &src, opacity, levels);
                for (d, s) in want.iter_mut().zip(&src).filter(|(_, s)| !is_clear(s)) {
                    *d = Dot::of(over(*d, faded(*s, opacity)), levels);
                }
                assert!(bits(&got) == bits(&want), "{levels:?} {opacity}");
            }
        }
    }
}
