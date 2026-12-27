//! Eight-bpc compositor output, either finished RGB or premultiplied rows
//! composited during conversion. No deep picture may use this path.
use effectcraft_raster::whole;
use effectcraft_raster::yuv::Codes420;
use effectcraft_raster::yuv::surface::{rgba8_pair, rgba8_pair_over};
use effectcraft_render::color::PxRect;
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteSurface {
    Nv12,
    P010Le,
}

impl ByteSurface {
    pub(crate) fn codes(self) -> Codes420 {
        match self {
            Self::Nv12 => Codes420::Eight,
            Self::P010Le => Codes420::Ten,
        }
    }

    fn stride(self, w: u32) -> Option<usize> {
        if w == 0 || !w.is_multiple_of(2) {
            return None;
        }
        (w as usize).checked_mul(if self == Self::Nv12 { 1 } else { 2 })
    }

    pub(crate) fn byte_len(self, w: u32, h: u32) -> Option<usize> {
        if h == 0 || !h.is_multiple_of(2) {
            return None;
        }
        let y = self.stride(w)?.checked_mul(h as usize)?;
        y.checked_add(y / 2)
    }

    pub(in crate::encode) fn pack(self, rgba: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
        let len = self.byte_len(w, h)?;
        let mut dst = Vec::new();
        dst.try_reserve_exact(len).ok()?;
        dst.resize(len, 0);
        self.write(&mut dst, rgba, PxRect { x0: 0, y0: 0, x1: w, y1: h }, w)?;
        Some(dst)
    }

    fn pair(self, rows: (&[[u8; 4]], &[[u8; 4]]), y: &mut [u8], uv: &mut [u8], x: usize, bg: Option<[f32; 3]>) -> Option<()> {
        match self {
            Self::Nv12 => write_pair(rows, y, uv, x, bg, |v| [whole(v + 0.5) as u8]),
            // Scale before rounding. Widening a rounded YUV8 code loses information.
            Self::P010Le => write_pair(rows, y, uv, x, bg, |v| ((whole(4.0 * v + 0.5) as u16) << 6).to_le_bytes()),
        }
    }

    pub(in crate::encode) fn pack_rows(self, rows: &effectcraft_render::ByteRows<'_>) -> Option<Vec<u8>> {
        match self {
            Self::Nv12 => self.pack_cells::<2>(rows),
            Self::P010Le => self.pack_cells::<4>(rows),
        }
    }

    // One horizontal cell is two Y samples or a CbCr pair, in storage bytes.
    fn pack_cells<const CELL: usize>(self, rows: &effectcraft_render::ByteRows<'_>) -> Option<Vec<u8>> {
        let (w, h) = rows.size();
        let stride = self.stride(w)?;
        let len = self.byte_len(w, h)?;
        let mut dst = Vec::new();
        dst.try_reserve_exact(len).ok()?;
        dst.resize(len, 0);
        let (y, uv) = dst.split_at_mut(len / 3 * 2);
        // Keep only the converted 2×2 cell. The active span overwrites
        // its destination, so only the margins need background stores.
        let fill = rows.background();
        let blank = [fill; 2];
        let mut bg_y = [[0; CELL]; 2];
        let mut bg_uv = [0; CELL];
        self.pair((&blank, &blank), bg_y.as_flattened_mut(), &mut bg_uv, 0, None)?;
        let pairs = y.par_chunks_exact_mut(2 * stride).zip(uv.par_chunks_exact_mut(stride));
        pairs.enumerate().try_for_each_init(Vec::new, |scratch, (i, (y, uv))| {
            // Only write uncovered cells. A second span must not refill
            // the first one's luma or chroma when it writes its left margin.
            let gap = |y: &mut [u8], uv: &mut [u8], start: usize, end: usize| {
                if start == end {
                    return;
                }
                let cells = start / 2..end / 2;
                let (top, bottom) = y.split_at_mut(stride);
                top.as_chunks_mut::<CELL>().0[cells.clone()].fill(bg_y[0]);
                bottom.as_chunks_mut::<CELL>().0[cells.clone()].fill(bg_y[1]);
                uv.as_chunks_mut::<CELL>().0[cells].fill(bg_uv);
            };
            let mut cursor = 0;
            if let Some((bg, runs)) = rows.over_pair_runs(i, scratch) {
                for run in runs {
                    if !run.top.is_empty() {
                        gap(y, uv, cursor, run.x);
                        self.pair((run.top, run.bottom), y, uv, run.x, Some(bg))?;
                        cursor = run.x + run.top.len();
                    }
                }
            } else {
                for (cols, pixels) in crate::encode::rows::packed_runs(rows, i, scratch, fill) {
                    gap(y, uv, cursor, cols.start);
                    self.pair(pixels.split_at_checked(cols.len())?, y, uv, cols.start, None)?;
                    cursor = cols.end;
                }
            }
            gap(y, uv, cursor, w as usize);
            Some(())
        })?;
        Some(dst)
    }

    pub(in crate::encode) fn patch(self, old: &[u8], rgba: &[u8], rect: PxRect, w: u32) -> Option<Vec<u8>> {
        // Earlier held frames may still be queued for submission.
        let mut dst = old.to_vec();
        self.write(&mut dst, rgba, rect, w)?;
        Some(dst)
    }

    pub(in crate::encode) fn write(self, dst: &mut [u8], rgba: &[u8], rect: PxRect, w: u32) -> Option<()> {
        let PxRect { x0, y0, x1, y1 } = rect;
        if x0 >= x1 || y0 >= y1 || x1 > w || [x0, y0, x1, y1].iter().any(|n| !n.is_multiple_of(2)) {
            return None;
        }
        let stride = self.stride(w)?;
        // Each two luma rows and their UV row occupy three equal pitches.
        let group = stride.checked_mul(3)?;
        if !dst.len().is_multiple_of(group) || y1 as usize / 2 > dst.len() / group {
            return None;
        }
        let (x, width) = (x0 as usize, (x1 - x0) as usize);
        let (top, end) = (y0 as usize, y1 as usize);
        let pair = width.checked_mul(8)?;
        if rgba.len() != pair.checked_mul((end - top) / 2)? {
            return None;
        }
        let (y, uv) = dst.split_at_mut(dst.len() / 3 * 2);
        let y = &mut y[top * stride..end * stride];
        let uv = &mut uv[top / 2 * stride..end / 2 * stride];
        // Only whole rows can copy both pitches. A leading repeat suggests
        // batching, but each reuse below still requires both rows to match.
        let (first, rest) = rgba.split_at(pair);
        if width == w as usize && rest.starts_with(first) {
            let band = ((end - top) / 2 / rayon::current_num_threads()).min(16);
            if band > 1 {
                let bands = y.par_chunks_mut(2 * stride * band).zip(uv.par_chunks_mut(stride * band));
                bands.zip(rgba.par_chunks(pair * band)).try_for_each(|((y, uv), src)| self.write_band(src, width, y, uv, stride))?;
                return Some(());
            }
        }
        let pairs = y.par_chunks_exact_mut(2 * stride).zip(uv.par_chunks_exact_mut(stride));
        pairs.zip(rgba.par_chunks_exact(pair)).try_for_each(|((y, uv), src)| {
            let rows = src.as_chunks::<4>().0.split_at(width);
            self.pair(rows, y, uv, x, None)
        })
    }

    fn write_band(self, rgba: &[u8], width: usize, y: &mut [u8], uv: &mut [u8], stride: usize) -> Option<()> {
        let mut previous: Option<(&[u8], &[u8], &[u8])> = None;
        let pairs = y.chunks_exact_mut(2 * stride).zip(uv.chunks_exact_mut(stride));
        for ((y, uv), src) in pairs.zip(rgba.chunks_exact(8 * width)) {
            if let Some((pixels, luma, chroma)) = previous
                && pixels == src
            {
                y.copy_from_slice(luma);
                uv.copy_from_slice(chroma);
                continue;
            }
            self.pair(src.as_chunks::<4>().0.split_at(width), y, uv, 0, None)?;
            previous = Some((src, y, uv));
        }
        Some(())
    }
}

#[inline]
fn write_pair<const N: usize>(
    rows: (&[[u8; 4]], &[[u8; 4]]),
    y: &mut [u8],
    uv: &mut [u8],
    x: usize,
    bg: Option<[f32; 3]>,
    code: impl Fn(f32) -> [u8; N],
) -> Option<()> {
    let (a, b) = rows;
    let end = x.checked_add(a.len())?;
    let (yt, yb) = y.split_at_mut_checked(uv.len())?;
    let yt = yt.as_chunks_mut::<N>().0.get_mut(x..end)?;
    let yb = yb.as_chunks_mut::<N>().0.get_mut(x..end)?;
    let uv = uv.as_chunks_mut::<N>().0.get_mut(x..end)?;
    match bg {
        Some(bg) => rgba8_pair_over([a, b], [yt, yb], uv, bg, code),
        None => rgba8_pair([a, b], [yt, yb], uv, code),
    }
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{Input, Pixels};
    use crate::pipeline::Picture;
    use effectcraft_raster::yuv::{Frame420, Yuv420};

    fn reference(layout: ByteSurface, rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
        let to = Yuv420::from(layout.codes());
        match to.convert(rgba, w as usize, h as usize) {
            Frame420::Bits8(p) => p.y.into_iter().chain(p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u, v])).collect(),
            Frame420::Bits10(p) => {
                p.y.into_iter().chain(p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u, v])).flat_map(|word| (word << 6).to_le_bytes()).collect()
            }
        }
    }

    #[test]
    fn byte_movie_patches_match_whole_planar_conversion_and_leave_holds_untouched() {
        let (w, h) = (38, 8);
        let rect = PxRect { x0: 4, y0: 2, x1: w, y1: 6 };
        let rgba: Vec<_> = (0..w * h).flat_map(|i| [i as u8, (i * 7) as u8, (i * 13) as u8, 255]).collect();
        let patch: Vec<_> =
            (0..(rect.x1 - rect.x0) * (rect.y1 - rect.y0)).flat_map(|i| if i % 3 == 0 { [166, 168, 0, 255] } else { [0, i as u8, 255, 255] }).collect();
        let mut full = rgba.clone();
        crate::pipeline::patch(&mut full, &patch, rect, w, 4);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let input = Input::ByteSurface(layout);
            let held = input.of_rgba8(rgba.clone(), w, h);
            let Some(Pixels::ByteSurface(actual, bytes)) = held.patched(&patch, rect, w) else { panic!("lost surface on partial redraw") };
            assert_eq!(actual, layout);
            assert_eq!(bytes, reference(layout, &full, w, h));
            assert!(held.patched(&patch[1..], rect, w).is_none());
            assert!(held.patched(&patch, PxRect { x0: 3, x1: w - 1, ..rect }, w).is_none());
            let Pixels::ByteSurface(_, old) = held else { panic!("missing held surface") };
            assert_eq!(old, reference(layout, &rgba, w, h));
            assert_ne!(bytes, old);
        }
    }

    #[test]
    fn separated_patches_share_a_canvas_without_touching_the_queued_picture() {
        let (w, h) = (70, 10);
        let rgba: Vec<_> = (0..w * h).flat_map(|i| [i as u8, (i * 7) as u8, (i * 13) as u8, 255]).collect();
        let left = PxRect { x0: 0, y0: 0, x1: 18, y1: 4 };
        let right = PxRect { x0: 36, y0: 4, x1: w, y1: h };
        let erase = [11, 12, 13, 255].repeat(18 * 4);
        let paint = [166, 168, 0, 255].repeat(34 * 6);
        let mut full = rgba.clone();
        crate::pipeline::patch(&mut full, &erase, left, w, 4);
        crate::pipeline::patch(&mut full, &paint, right, w, 4);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let old = Input::ByteSurface(layout).of_rgba8(rgba.clone(), w, h);
            let parts = vec![(left, erase.clone()), (right, paint.clone())];
            let Some(Pixels::ByteSurface(mode, bytes)) = old.patched_parts(parts, w) else { panic!("missing split surface") };
            assert_eq!(mode, layout);
            assert_eq!(bytes, reference(layout, &full, w, h));
            assert!(old.patched_parts(vec![(left, erase.clone()), (right, paint[1..].to_vec())], w).is_none());
            let Pixels::ByteSurface(_, queued) = old else { panic!() };
            assert_eq!(queued, reference(layout, &rgba, w, h));
        }
    }

    #[test]
    fn repeated_byte_rows_preserve_exceptions_and_patch_margins() {
        // A single worker gives several full bands followed by a short band.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let (w, h) = (98usize, 70usize);
        let pair: Vec<u8> = (0..2 * w).flat_map(|i| [(i % 16) as u8, (i / w * 211) as u8, (i % 8 * 31) as u8, 255]).collect();
        let mut rgba = pair.repeat(h / 2);
        // Break the last pixel of a repeated horizontal block, the final
        // scalar cell, a band boundary and the short last band.
        for (x, y) in [(47, 5), (97, 31), (0, 32), (17, 69)] {
            rgba[(y * w + x) * 4] = 255;
        }
        let rect = PxRect { x0: 2, y0: 0, x1: w as u32 - 2, y1: h as u32 };
        let patch = [166, 168, 0, 255].repeat((w - 4) * h);
        let (w, h) = (w as u32, h as u32);
        let mut full = rgba.clone();
        crate::pipeline::patch(&mut full, &patch, rect, w, 4);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let old = pool.install(|| layout.pack(&rgba, w, h)).unwrap();
            assert_eq!(old, reference(layout, &rgba, w, h));
            let changed = pool.install(|| layout.patch(&old, &patch, rect, w)).unwrap();
            assert_eq!(changed, reference(layout, &full, w, h));
        }
    }

    #[test]
    fn odd_byte_picture_retains_requested_planar_depth() {
        let rgba = [166, 168, 0, 255].repeat(9);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let Pixels::Yuv420(_, frame) = Input::ByteSurface(layout).of_rgba8(rgba.clone(), 3, 3) else { panic!("expected planar retry") };
            assert_eq!(frame, Yuv420::from(layout.codes()).convert(&rgba, 3, 3));
        }
    }
}
