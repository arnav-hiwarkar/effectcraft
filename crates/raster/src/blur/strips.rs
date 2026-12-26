//! Box passes in strips: a few rows, then a few columns, at a time, with every pass of an axis
//! done while the strip is in the cache. Pass by pass over a whole frame, six passes read and
//! write a 4K picture (130 MB) twelve times over, which no cache holds and all cores wait for.

use rayon::prelude::*;

use crate::wide::wide;

/// Values worked on side by side along a row: four rows of pixels, or sixteen of a mask.
const ROWS: usize = 16;
/// Values worked on side by side along a column of all but the narrowest pictures: eight columns
/// of pixels, or 32 of a mask.
const COLS: usize = 32;

/// One box pass of radius `r` (window 2r + 1) along `src` into `out`: a running sum, started
/// afresh every `block` steps. `repeat` = the ends extend, otherwise zero.
fn pass<const M: usize>(src: &[[f32; M]], out: &mut [[f32; M]], r: usize, block: usize, repeat: bool) {
    wide(
        #[inline(always)]
        || pass_loops(src, out, r, block, repeat),
    )
}

#[inline(always)]
fn pass_loops<const M: usize>(src: &[[f32; M]], out: &mut [[f32; M]], r: usize, block: usize, repeat: bool) {
    let (Some(&first), Some(&last)) = (src.first(), src.last()) else { return };
    let end = src.len() - 1;
    let norm = 1.0 / r.saturating_mul(2).saturating_add(1) as f32;
    let (before, after) = if repeat { (first, last) } else { ([0.0; M], [0.0; M]) };
    let add = |acc: &mut [f32; M], p: &[f32; M], k: f32| {
        // A zero count adds nothing (0 * NaN would be NaN).
        if k != 0.0 {
            for (a, p) in acc.iter_mut().zip(p) {
                *a += p * k;
            }
        }
    };
    for (b, out) in out.chunks_mut(block).enumerate() {
        let at = b * block;
        // The starting window: what lies inside once each, and the repeated ends counted rather
        // than visited (a radius far past the line would otherwise loop over it).
        let mut acc = [0.0f32; M];
        for p in &src[at.saturating_sub(r)..=at.saturating_add(r).min(end)] {
            add(&mut acc, p, 1.0);
        }
        if repeat {
            add(&mut acc, &first, r.saturating_sub(at) as f32);
            add(&mut acc, &last, at.saturating_add(r).saturating_sub(end) as f32);
        }
        for (i, o) in (at..).zip(out) {
            let enter = src.get(i.saturating_add(r).saturating_add(1)).unwrap_or(&after);
            let leave = if i >= r { &src[i - r] } else { &before };
            for c in 0..M {
                o[c] = acc[c] * norm;
                acc[c] += enter[c] - leave[c];
            }
        }
    }
}

/// All `radii` over the strip in `a`, with `b` as the other buffer. The result is in `a` after
/// an even number of passes and in `b` after an odd one.
fn passes<const M: usize>(a: &mut [[f32; M]], b: &mut [[f32; M]], radii: &[usize], block: impl Fn(usize) -> usize, repeat: bool) {
    let (mut from, mut to) = (a, b);
    for &r in radii {
        pass(from, to, r, block(r), repeat);
        std::mem::swap(&mut from, &mut to);
    }
}

/// Along the rows of `src` (width `w`) into `out`, which holds zeros. Which strips of `ROWS / N`
/// rows it wrote: the others are still zero.
fn rows<const N: usize>(src: &[[f32; N]], out: &mut [[f32; N]], w: usize, radii: &[usize], repeat: bool) -> Vec<bool> {
    let strip = w * (ROWS / N);
    let buffers = || (vec![[0.0f32; ROWS]; w], vec![[0.0f32; ROWS]; w]);
    out.par_chunks_mut(strip)
        .zip(src.par_chunks(strip))
        .map_init(buffers, |(a, b), (out, src)| {
            // Blurring nothing leaves nothing.
            if src.iter().flatten().all(|v| *v == 0.0) {
                return false;
            }
            if src.len() < strip {
                a.fill([0.0; ROWS]);
            }
            for (k, row) in src.chunks(w).enumerate() {
                for (s, p) in a.iter_mut().zip(row) {
                    s[k * N..(k + 1) * N].copy_from_slice(p);
                }
            }
            // One running sum along the whole row.
            passes(a, b, radii, |_| w, repeat);
            let done = if radii.len().is_multiple_of(2) { a } else { b };
            for (k, row) in out.chunks_mut(w).enumerate() {
                for (s, p) in done.iter().zip(row) {
                    p.copy_from_slice(&s[k * N..(k + 1) * N]);
                }
            }
            true
        })
        .collect()
}

/// Along the columns of `img` (width `w`, height `h`), `COLS` values side by side, in place. `wrote` is what [`rows`] says of
/// `img`: reading memory nobody wrote before writing it costs a page fault more, on every core.
fn cols<const N: usize, const COLS: usize>(img: &mut [[f32; N]], wrote: &[bool], w: usize, h: usize, radii: &[usize], repeat: bool) {
    let wide = COLS / N;
    // A few strips at a time, so what they are worked out in is far smaller than the picture.
    let count = w.div_ceil(wide).min(4 * rayon::current_num_threads().max(4));
    let mut strips = vec![0.0f32; count * h * COLS];
    let mut others = vec![0.0f32; count * h * COLS];
    let mut drawn = vec![false; count];
    for left in (0..w).step_by(count * wide) {
        let span = |i: usize| (left + i * wide).min(w)..(left + (i + 1) * wide).min(w);
        let src = &*img;
        let buffers = strips.as_chunks_mut::<COLS>().0.par_chunks_mut(h).zip(others.as_chunks_mut::<COLS>().0.par_chunks_mut(h));
        buffers.zip(&mut drawn).enumerate().for_each(|(i, ((strip, other), drawn))| {
            // Blurring nothing leaves nothing (a negative zero is not nothing: it becomes zero).
            let rows = || src.chunks(w).enumerate().filter(|(y, _)| wrote[y / (ROWS / N)]);
            *drawn = rows().any(|(_, row)| row[span(i)].iter().flatten().any(|v| v.to_bits() != 0));
            if !*drawn {
                return;
            }
            // The last pass has to end in `strip`.
            let (a, b) = if radii.len().is_multiple_of(2) { (strip, other) } else { (other, strip) };
            a.fill([0.0; COLS]);
            for (y, row) in rows() {
                for (s, p) in a[y].chunks_mut(N).zip(&row[span(i)]) {
                    s.copy_from_slice(p);
                }
            }
            // Sums started afresh every few hundred rows keep their rounding error small.
            passes(a, b, radii, |r| r.saturating_mul(4).clamp(32, 256), repeat);
        });
        // 32 rows of a strip share a page of memory.
        img.par_chunks_mut(w * 32).enumerate().for_each(|(b, out)| {
            for (i, strip) in strips.as_chunks::<COLS>().0.chunks(h).enumerate().filter(|(i, _)| drawn[*i]) {
                for (row, s) in out.chunks_mut(w).zip(&strip[b * 32..]) {
                    for (p, s) in row[span(i)].iter_mut().zip(s.chunks(N)) {
                        p.copy_from_slice(s);
                    }
                }
            }
        });
    }
}

/// `src` (`w` x `h`) after box passes of radii `rx` along its rows, then `ry` along its columns.
/// Radii of 0 change nothing.
pub(super) fn boxes<const N: usize>(src: &[[f32; N]], w: usize, h: usize, rx: &[usize], ry: &[usize], repeat: bool) -> Vec<[f32; N]> {
    let blurs = |radii: &[usize]| -> Vec<usize> { radii.iter().copied().filter(|&r| r > 0).collect() };
    let (rx, ry) = (blurs(rx), blurs(ry));
    if w == 0 || h == 0 {
        return src.to_vec();
    }
    let (mut out, mut wrote);
    if rx.is_empty() {
        out = src.to_vec();
        out.resize(w * h, [0.0; N]);
        wrote = vec![true; h];
    } else {
        out = vec![[0.0; N]; w * h];
        wrote = rows(src, &mut out, w, &rx, repeat);
        wrote.resize(h.div_ceil(ROWS / N), false);
    }
    if !ry.is_empty() {
        // (a strip is as wide for a picture of one column)
        if w * N * 2 < COLS {
            cols::<N, N>(&mut out, &wrote, w, h, &ry, repeat);
        } else {
            cols::<N, COLS>(&mut out, &wrote, w, h, &ry, repeat);
        }
    }
    out
}
