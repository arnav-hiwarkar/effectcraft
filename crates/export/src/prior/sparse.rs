//! Stationary, aligned interior of two admitted patches. Decide the entire
//! conversion set before cloning anything so every miss can use the dense path.

use std::borrow::Cow;

use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420, rgba_to_yuv420_pair};
use effectcraft_render::color::PxRect;

use crate::lattice::{Candidate, Price, cheapest};
use crate::pipeline::patch;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 16;
const MAX_DIRTY: usize = 32;
const SAMPLES: u32 = 16;

pub(super) struct Plan {
    dirty: Vec<PxRect>,
    pub(super) dirty_px: u64,
}

fn area(rect: PxRect) -> u64 {
    u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0)
}

/// The input is tightly packed to the band, while both rectangles use canvas coordinates.
fn rows(rgba: &[u8], band: PxRect, tile: PxRect) -> impl Iterator<Item = &[u8]> {
    let stride = (band.x1 - band.x0) as usize * 4;
    let top = (tile.y0 - band.y0) as usize * stride;
    let end = (tile.y1 - band.y0) as usize * stride;
    let left = (tile.x0 - band.x0) as usize * 4;
    let right = (tile.x1 - band.x0) as usize * 4;
    rgba[top..end].chunks_exact(stride).map(move |row| &row[left..right])
}

impl Plan {
    pub(super) fn between(old: &[u8], new: &[u8], band: PxRect) -> Option<Self> {
        let cols = (band.x1 - band.x0).div_ceil(WIDTH);
        let count = cols.checked_mul((band.y1 - band.y0).div_ceil(HEIGHT))?;
        if !(SAMPLES..=4096).contains(&count) {
            return None;
        }
        // The final clipped tile is still even in each dimension.
        let tile = |i: u32| {
            let x0 = band.x0 + i % cols * WIDTH;
            let y0 = band.y0 + i / cols * HEIGHT;
            PxRect { x0, y0, x1: x0.saturating_add(WIDTH).min(band.x1), y1: y0.saturating_add(HEIGHT).min(band.y1) }
        };

        // Reject dense video cheaply. No sampled match goes into the proof.
        let mut misses = 0;
        for i in 0..SAMPLES {
            // Include both ends so a grid with 16 columns does not always
            // sample the first column when the number of rows is also 16.
            let t = tile(i * (count - 1) / (SAMPLES - 1));
            let n = ((t.x1 - t.x0) as usize * 4).min(64);
            if rows(old, band, t).next()?[..n] != rows(new, band, t).next()?[..n] {
                misses += 1;
                if misses == 4 {
                    return None;
                }
            }
        }

        let mut dirty = Vec::new();
        dirty.try_reserve_exact(MAX_DIRTY).ok()?;
        let mut dirty_px = 0;
        for t in (0..count).map(tile) {
            if rows(old, band, t).eq(rows(new, band, t)) {
                continue;
            }
            dirty_px += area(t);
            if dirty.len() == MAX_DIRTY || dirty_px > area(band) / 4 {
                return None;
            }
            dirty.push(t);
        }
        // The edge scan already handled a wholly identical stationary patch.
        // Comparing the patches is a sunk cost. Dense conversion visits the whole
        // band. Charge for packing, conversion, comparison and dispatch.
        // Budget one packed tile plus its planes at the widest sample depth.
        // Assume a clone for both paths until all converted samples match.
        let dense = Price { work: area(band), scratch_bytes: u64::MAX, output_bits: 0, distortion: 0 };
        let sparse = Price { work: dirty_px * 3 + dirty.len() as u64 * 64, scratch_bytes: u64::from(WIDTH * HEIGHT * 7), ..dense };
        let patch = (!dirty.is_empty()).then_some(Self { dirty, dirty_px });
        cheapest(
            dense,
            [Candidate { certificate: Some(None), price: dense, confidence: 0 }, Candidate { certificate: patch.map(Some), price: sparse, confidence: 0 }],
        )?
    }

    /// All clean cells are already in place. Until the first differing code,
    /// the original picture also contains every dirty cell processed so far.
    pub(super) fn apply<'a>(&self, to: Yuv420, old: &'a Frame420, rgba: &[u8], band: PxRect, w: u32) -> Option<Cow<'a, Frame420>> {
        let mut out = Cow::Borrowed(old);
        let mut scratch = [0; (WIDTH * HEIGHT * 4) as usize];
        for &t in &self.dirty {
            let (width, height) = ((t.x1 - t.x0) as usize, (t.y1 - t.y0) as usize);
            let packed = &mut scratch[..width * height * 4];
            for (src, dst) in rows(rgba, band, t).zip(packed.chunks_exact_mut(width * 4)) {
                dst.copy_from_slice(src);
            }
            // Keep the direct Eight kernel and its raster-order chroma sum.
            if to.codes == Codes420::Eight {
                apply_eight(&mut out, packed, t, w, &mut [0; 3 * WIDTH as usize], true)?;
            } else {
                // Mean chroma and ten-bit rounding belong to the current converter.
                let tile = to.convert(packed, width, height);
                match (&out, &tile) {
                    (Cow::Borrowed(Frame420::Bits8(prev)), Frame420::Bits8(src)) if equal(prev, src, t, w) => continue,
                    (Cow::Borrowed(Frame420::Bits10(prev)), Frame420::Bits10(src)) if equal(prev, src, t, w) => continue,
                    _ => {}
                }
                match (out.to_mut(), &tile) {
                    (Frame420::Bits8(dst), Frame420::Bits8(src)) => place(dst, src, t, w),
                    (Frame420::Bits10(dst), Frame420::Bits10(src)) => place(dst, src, t, w),
                    _ => return None,
                }
            }
        }
        Some(out)
    }
}

/// Stage just one row pair while testing equality. After the first miss the
/// same kernel can write directly into the private copy, even within a tile.
/// With cloning disabled a mismatch returns immediately to the parallel patcher.
pub(super) fn apply_eight(out: &mut Cow<'_, Frame420>, packed: &[u8], t: PxRect, w: u32, scratch: &mut [u8], clone_on_change: bool) -> Option<()> {
    let (stride, cw) = (w as usize, w.div_ceil(2) as usize);
    let width = t.x1.checked_sub(t.x0)? as usize;
    if width == 0 || !width.is_multiple_of(2) {
        return None;
    }
    let (luma, chroma) = scratch.get_mut(..width.checked_mul(3)?)?.split_at_mut(2 * width);
    let (cb, cr) = chroma.split_at_mut(width / 2);
    for (i, pair) in packed.chunks_exact(width * 8).enumerate() {
        let y = (t.y0 as usize + 2 * i) * stride + t.x0 as usize;
        let c = ((t.y0 / 2) as usize + i) * cw + (t.x0 / 2) as usize;
        if let Cow::Owned(Frame420::Bits8(dst)) = out {
            rgba_to_yuv420_pair(pair, &mut dst.y[y..], stride, &mut dst.u[c..], &mut dst.v[c..]);
            continue;
        }
        let Frame420::Bits8(prev) = out.as_ref() else { return None };
        rgba_to_yuv420_pair(pair, luma, width, cb, cr);
        let (top, bottom) = luma.split_at(width);
        if top == &prev.y[y..y + width] && bottom == &prev.y[y + stride..][..width] && cb == &prev.u[c..][..width / 2] && cr == &prev.v[c..][..width / 2] {
            continue;
        }
        if !clone_on_change {
            return None;
        }
        let Frame420::Bits8(dst) = out.to_mut() else { return None };
        dst.y[y..y + width].copy_from_slice(top);
        dst.y[y + stride..][..width].copy_from_slice(bottom);
        dst.u[c..][..width / 2].copy_from_slice(cb);
        dst.v[c..][..width / 2].copy_from_slice(cr);
    }
    Some(())
}

fn equal<T: Eq>(prev: &Planes<T>, src: &Planes<T>, t: PxRect, w: u32) -> bool {
    let same = |canvas: &[T], tile: &[T], scale: u32| {
        let stride = w.div_ceil(scale) as usize;
        let x = (t.x0 / scale) as usize;
        let width = ((t.x1 - t.x0) / scale) as usize;
        let rows = &canvas[(t.y0 / scale) as usize * stride..(t.y1 / scale) as usize * stride];
        rows.chunks_exact(stride).map(|row| &row[x..x + width]).eq(tile.chunks_exact(width))
    };
    same(&prev.y, &src.y, 1) && same(&prev.u, &src.u, 2) && same(&prev.v, &src.v, 2)
}

fn place<T: Copy>(dst: &mut Planes<T>, src: &Planes<T>, t: PxRect, w: u32) {
    let half = PxRect { x0: t.x0 / 2, y0: t.y0 / 2, x1: t.x1 / 2, y1: t.y1 / 2 };
    patch(&mut dst.y, &src.y, t, w, 1);
    patch(&mut dst.u, &src.u, half, w.div_ceil(2), 1);
    patch(&mut dst.v, &src.v, half, w.div_ceil(2), 1);
}
