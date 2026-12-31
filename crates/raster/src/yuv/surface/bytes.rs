//! Byte canvases, either already flattened or composited here at RGB8 precision.
use super::WriteError;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use super::native;
use crate::yuv::{BLOCK, luma_chroma};

/// Convert two equal even-width RGBA8 rows to Y and interleaved CbCr, ignoring
/// alpha. Each destination slice starts at the first affected sample and has
/// one sample per input column. The pure `code` function maps an unrounded
/// limited-range value in 8-bit units to its final storage bytes.
/// A malformed pair is refused before any plane is touched.
#[inline]
pub fn rgba8_pair<const N: usize>(rows: [&[[u8; 4]]; 2], y: [&mut [[u8; N]]; 2], uv: &mut [[u8; N]], code: impl Fn(f32) -> [u8; N]) -> Result<(), WriteError> {
    pair::<N, false>(rows, y, uv, std::convert::identity, code)
}

/// As [`rgba8_pair`], with premultiplied byte rows. Match `Pack::Over`
/// before the matrix, including expansion by multiplication and RGB8 rounding.
/// The output code still rounds only once, at its requested precision.
#[inline]
pub fn rgba8_pair_over<const N: usize>(
    rows: [&[[u8; 4]]; 2],
    y: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    bg: [f32; 3],
    code: impl Fn(f32) -> [u8; N],
) -> Result<(), WriteError> {
    let finite = bg.iter().all(|v| v.is_finite());
    let flatten = |p: [u8; 4]| {
        if p[3] == 255 && finite { p } else { crate::over_bytes(crate::expand_u8(p), bg).map(|v| v as u8) }
    };
    pair::<N, true>(rows, y, uv, flatten, code)
}

#[inline]
fn pair<const N: usize, const PREMULTIPLIED: bool>(
    [a, b]: [&[[u8; 4]]; 2],
    [yt, yb]: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    flatten: impl Fn([u8; 4]) -> [u8; 4],
    code: impl Fn(f32) -> [u8; N],
) -> Result<(), WriteError> {
    let width = a.len();
    if width == 0 || !width.is_multiple_of(2) || N == 0 {
        return Err(WriteError::InvalidDimensions);
    }
    if b.len() != width {
        return Err(WriteError::InvalidSourceLength);
    }
    if yt.len() != width || yb.len() != width {
        return Err(WriteError::InvalidLumaPlane);
    }
    if uv.len() != width {
        return Err(WriteError::InvalidChromaPlane);
    }

    // Whole bands keep chroma phase and native block boundaries. On dense
    // misses leave the entire pending span for a single matrix dispatch.
    const RUN: usize = 4 * BLOCK;
    let mut start = 0;
    // Keep the clear cell even when a solid mark interrupts the background.
    let mut cells = [None; 2];
    for (i, (top, bottom)) in a.as_chunks::<RUN>().0.iter().zip(b.as_chunks::<RUN>().0).enumerate() {
        let x = i * RUN;
        let pixel = top[0];
        let clear = pixel == [0; 4];
        let solid = PREMULTIPLIED
            && pixel == top[1]
            && pixel == bottom[0]
            && if clear {
                top == &[[0; 4]; RUN] && bottom == &[[0; 4]; RUN]
            } else {
                // One-pixel shift equality proves a constant top row.
                top[1..] == top[..RUN - 1] && top == bottom
            };
        // A band can contain several different native vectors. A match
        // requires both entire rows, including RGB under zero alpha.
        if !solid && (x == 0 || pixel != a[x - RUN] || bottom[0] != b[x - RUN] || top[..] != a[x - RUN..x] || bottom[..] != b[x - RUN..x]) {
            continue;
        }
        // A sparse mark can make the preceding band miss even when its
        // last three blocks match this solid. Refine only at a proven
        // solid boundary. BLOCK preserves the native widths and UV phase.
        let mut left = x;
        if solid && start < x {
            let colour = [pixel; BLOCK];
            while left > start && a[left - BLOCK..left] == colour && b[left - BLOCK..left] == colour {
                left -= BLOCK;
            }
        }
        if start < left {
            convert([&a[start..left], &b[start..left]], [&mut yt[start..left], &mut yb[start..left]], &mut uv[start..left], &flatten, &code);
        }
        start = x + RUN;
        if !solid {
            // The preceding band is now complete, even on the first hit
            // after a long unconverted span. Reuse its final codes verbatim.
            for dst in [&mut *yt, &mut *yb, &mut *uv] {
                dst.copy_within(x - RUN..x, x);
            }
            continue;
        }
        // Use the same 2×2 conversion as a short tail. This includes
        // RGB8 rounding, non-finite backgrounds and P010 alignment.
        let slot = &mut cells[usize::from(!clear)];
        let (luma, chroma) = match *slot {
            Some((key, cell)) if key == pixel => cell,
            _ => {
                blocks::<2, N>(&top[..2], &bottom[..2], &mut yt[x..x + 2], &mut yb[x..x + 2], &mut uv[x..x + 2], &flatten, &code);
                let cell = (yt[x], [uv[x], uv[x + 1]]);
                *slot = Some((pixel, cell));
                cell
            }
        };
        // Only enter a full next band if its last pixel differs. With
        // a matching prefix it then cannot be solid or repeat this band,
        // so the next iteration leaves its suffix pending for conversion.
        // A short block is eligible only at the very end of the row.
        let mut remaining = (width - start).min(RUN);
        if remaining < RUN || a[start + RUN - 1] != pixel || b[start + RUN - 1] != pixel {
            let colour = [pixel; BLOCK];
            while remaining > 0 {
                let len = remaining.min(BLOCK);
                if a[start..start + len] != colour[..len] || b[start..start + len] != colour[..len] {
                    break;
                }
                start += len;
                remaining -= len;
            }
        }
        yt[left..start].fill(luma);
        yb[left..start].fill(luma);
        uv[left..start].as_chunks_mut::<2>().0.fill(chroma);
    }
    if start < width {
        convert([&a[start..], &b[start..]], [&mut yt[start..], &mut yb[start..]], &mut uv[start..], &flatten, &code);
    }
    Ok(())
}

#[inline]
fn convert<const N: usize>(
    [a, b]: [&[[u8; 4]]; 2],
    [yt, yb]: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    flatten: &impl Fn([u8; 4]) -> [u8; 4],
    code: &impl Fn(f32) -> [u8; N],
) {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if let Some(cpu) = crate::yuv::dispatch::detect(a.len()) {
        let rgb = |p, _, _| {
            let [r, g, b, _] = flatten(p);
            [r, g, b].map(crate::yuv::dispatch::normalize)
        };
        native::run(cpu, [a, b], [&mut *yt, &mut *yb], uv, None, &rgb, code);
        let end = a.len() / native::WIDTH * native::WIDTH;
        blocks::<2, N>(&a[end..], &b[end..], &mut yt[end..], &mut yb[end..], &mut uv[end..], flatten, code);
        return;
    }
    let full = a.len() / BLOCK * BLOCK;
    blocks::<BLOCK, N>(&a[..full], &b[..full], &mut yt[..full], &mut yb[..full], &mut uv[..full], flatten, code);
    blocks::<2, N>(&a[full..], &b[full..], &mut yt[full..], &mut yb[full..], &mut uv[full..], flatten, code);
}

#[inline]
fn blocks<const B: usize, const N: usize>(
    top: &[[u8; 4]],
    bottom: &[[u8; 4]],
    yt: &mut [[u8; N]],
    yb: &mut [[u8; N]],
    uv: &mut [[u8; N]],
    flatten: &impl Fn([u8; 4]) -> [u8; 4],
    code: &impl Fn(f32) -> [u8; N],
) {
    let rgb = top.as_chunks::<B>().0.iter().zip(bottom.as_chunks::<B>().0);
    let luma = yt.as_chunks_mut::<B>().0.iter_mut().zip(yb.as_chunks_mut::<B>().0);
    for (((a, b), (ya, yb)), pairs) in rgb.zip(luma).zip(uv.as_chunks_mut::<B>().0) {
        let y = |l| code(16.0 + 219.0 * l);
        // Match the native scanline shortcut on full portable blocks. Keep
        // both contributions in raster order even when the rows are equal.
        let same = B == BLOCK && a[0] == b[0] && a == b;
        let a = luma_chroma(&a.map(flatten), ya, y);
        let b = if same {
            *yb = *ya;
            a
        } else {
            luma_chroma(&b.map(flatten), yb, y)
        };
        for (i, pair) in pairs.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let j = 2 * i;
            *pair = [0, 1].map(|c| code(128.0 + 224.0 * (a[c][j] + a[c][j + 1] + b[c][j] + b[c][j + 1]) / 4.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare<const N: usize>(rows: [&[[u8; 4]]; 2], bg: [f32; 3], code: impl Fn(f32) -> [u8; N]) -> Result<(), WriteError> {
        let width = rows[0].len();
        let [mut a, mut b, mut uv]: [_; 3] = std::array::from_fn(|_| vec![[0xa5; N]; width]);
        rgba8_pair_over(rows, [&mut a, &mut b], &mut uv, bg, &code)?;
        let mut packed = [rows[0].to_vec(), rows[1].to_vec()];
        for row in &mut packed {
            crate::Pack::Over(bg).convert(row);
        }
        let [mut y0, mut y1, mut chroma]: [_; 3] = std::array::from_fn(|_| vec![[0; N]; width]);
        rgba8_pair([&packed[0], &packed[1]], [&mut y0, &mut y1], &mut chroma, &code)?;
        assert_eq!([&a, &b, &uv], [&y0, &y1, &chroma]);

        // Both surface paths reuse repeats. Check against the independent
        // planar converter as well so a shared false hit cannot pass.
        let mut y = vec![[0; N]; 2 * width];
        let mut u = vec![[0; N]; width / 2];
        let mut v = u.clone();
        crate::yuv::yuv420_row_pair(packed.concat().as_flattened(), &mut y, &mut u, &mut v, code);
        assert_eq!(&y[..width], a);
        assert_eq!(&y[width..], b);
        assert_eq!(uv, u.into_iter().zip(v).flat_map(|(u, v)| [u, v]).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn solid_prefix_leaves_the_mixed_suffix_ready_for_a_repeat_and_a_short_tail() -> Result<(), WriteError> {
        let colour = [53, 0, 17, 91];
        let bg = [0.26, 0.54, 0.82];
        let top = [colour; 4 * 64 + 62];
        let mut bottom = top;
        // A, B, B, A. Only the last alpha in B differs. Its first three
        // blocks are filled from A before B becomes the source of a copy.
        bottom[127][3] = 255;
        bottom[191][3] = 255;
        for tail in [0, 2, 8, 14, 16, 18, 30, 32, 46, 62] {
            let width = 4 * 64 + tail;
            for edited in [false, true] {
                let mut changed = top;
                if edited {
                    changed[width - 1] = [0, 0, 255, 255];
                }
                let rows = [&changed[..width], &bottom[..width]];
                compare(rows, bg, |v| [crate::whole(v + 0.5) as u8])?;
                compare(rows, bg, super::super::p010)?;
            }
        }
        Ok(())
    }

    #[test]
    fn sparse_suffix_before_a_solid_stops_at_the_last_mark_in_either_row() -> Result<(), WriteError> {
        let bg = [0.73, 0.24, 0.52];
        for colour in [[0; 4], [26, 11, 3, 72], [166, 168, 0, 255]] {
            for x in [0, 15, 16, 31, 32, 47, 48, 63] {
                let mut top = [colour; 258];
                let mut bottom = top;
                top[x][0] ^= 16;
                // A second interrupted band, this time with only a bottom
                // alpha edit. Its prefix must not overwrite the first mark.
                bottom[128 + x][3] ^= 64;
                compare([&top, &bottom], bg, |v| [crate::whole(v + 0.5) as u8])?;
                compare([&top, &bottom], bg, super::super::p010)?;
            }
        }
        Ok(())
    }

    #[test]
    fn portable_scanlines_keep_an_alpha_edit_in_the_last_column_of_one_block() {
        const W: usize = 3 * BLOCK;
        let top: [_; W] = std::array::from_fn(|x| [x as u8, (2 * x) as u8, (3 * x) as u8, 160]);
        let mut bottom = top;
        let edit = 2 * BLOCK - 1;
        bottom[edit][3] = 252;
        let flatten = |p| crate::over_bytes(crate::expand_u8(p), [0.41, 0.72, 0.19]).map(|v| v as u8);
        let code = super::super::p010;
        // Exercise the portable kernel even when this host has native SIMD.
        let [mut a, mut b, mut uv] = [[[0; 2]; W]; 3];
        blocks::<BLOCK, 2>(&top, &bottom, &mut a, &mut b, &mut uv, &flatten, &code);
        let [mut y0, mut y1, mut chroma] = [[[0; 2]; W]; 3];
        blocks::<2, 2>(&top, &bottom, &mut y0, &mut y1, &mut chroma, &flatten, &code);
        assert_ne!(a[edit], b[edit]);
        assert_eq!([a, b, uv], [y0, y1, chroma]);
    }

    #[test]
    fn repeated_bands_after_a_mixed_prefix_keep_late_one_row_edits_and_tail() -> Result<(), WriteError> {
        let mut top = [[0; 4]; 7 * 64 + 14];
        let mut bottom = top;
        for (i, (a, b)) in top.iter_mut().zip(&mut bottom).enumerate() {
            let x = (i % 64) as u8;
            *a = [x, 2 * x, 0, 160];
            *b = [0, 63 - x, 2 * x, 192];
        }
        // A leading miss, then a chain of hits, a changed band, the
        // original band again, and a repeat immediately before the tail.
        top[3] = [166, 168, 0, 255];
        bottom[5 * 64 - 1][3] = 255;
        top[7 * 64 + 13] = [0, 0, 255, 255];
        for bg in [[0.76, 0.12, 0.55], [1.0, f32::INFINITY, 0.25]] {
            compare([&top, &bottom], bg, |v| [crate::whole(v + 0.5) as u8])?;
            compare([&top, &bottom], bg, super::super::p010)?;
        }
        Ok(())
    }

    #[test]
    fn uniform_colours_do_not_share_codes_across_alpha_changes_or_hide_late_edits() -> Result<(), WriteError> {
        let opaque = [166, 168, 0, 255];
        let tint = [65, 23, 17, 94];
        let colours = [opaque, tint, tint, [65, 23, 17, 213], [0; 4], opaque, [11, 0, 0, 0], tint];
        let mut top = [[0; 4]; 514];
        for (run, colour) in top.as_chunks_mut::<64>().0.iter_mut().zip(colours) {
            run.fill(colour);
        }
        let mut bottom = top;
        for edited in [false, true] {
            if edited {
                // An identical pair of rows can still contain a colour change.
                top[127][0] = 1;
                bottom[127] = top[127];
                // The very last alpha in just one row invalidates the cell.
                bottom[511][3] = 255;
            }
            for bg in [[0.37, 0.04, 0.86], [f32::NAN, 1.2, f32::INFINITY]] {
                compare([&top, &bottom], bg, |v| [crate::whole(v + 0.5) as u8])?;
                compare([&top, &bottom], bg, super::super::p010)?;
            }
        }
        Ok(())
    }

    #[test]
    fn clear_runs_preserve_every_mixed_cell_and_the_last_pair() -> Result<(), WriteError> {
        const W: usize = 514;
        // Offset the input slices independently of the output chroma grid.
        let mut top = [[0; 4]; W + 1];
        let mut bottom = top;
        for bg in [[0.19, 0.53, 0.71], [f32::INFINITY, f32::NAN, -0.25]] {
            for marked in [false, true] {
                top.fill([0; 4]);
                bottom.fill([0; 4]);
                if marked {
                    top[128] = [81, 0, 0, 81];
                    bottom[129] = [0, 0, 97, 97];
                    bottom[320] = [0, 41, 0, 0]; // RGB under zero alpha
                    top[448] = [0, 0, 0, 254]; // alpha alone changes the background
                    bottom[W] = [166, 168, 0, 255];
                }
                let rows = [&top[1..], &bottom[1..]];
                compare(rows, bg, |v| [crate::whole(v + 0.5) as u8])?;
                compare(rows, bg, super::super::p010)?;
            }
        }
        Ok(())
    }

    #[test]
    fn clear_prefix_cannot_hide_an_invalid_pair() {
        let src = [[0; 4]; 131];
        for (width, chroma) in [(131, 131), (130, 128)] {
            let [mut a, mut b, mut uv] = [[[7]; 131]; 3];
            let rows = [&src[..width]; 2];
            let result = rgba8_pair_over(rows, [&mut a[..width], &mut b[..width]], &mut uv[..chroma], [0.0; 3], |_| [0]);
            assert!(result.is_err());
            assert_eq!([a, b, uv], [[[7]; 131]; 3]);
        }
    }

    #[test]
    fn fused_alpha_matches_packing_for_repeated_blocks_and_a_short_tail() -> Result<(), WriteError> {
        const W: usize = 258;
        let mut top = [[0; 4]; W];
        for (i, p) in top.iter_mut().enumerate() {
            let a = i as u8;
            *p = [a, a / 2, a / 3, a];
        }
        let mut bottom = top;
        bottom[15][3] += 1;
        bottom[W - 1] = [166, 168, 0, 255];
        for bg in [[0.2, 0.5, 0.7], [1.2, -0.1, f32::INFINITY]] {
            let mut packed = [top, bottom];
            crate::Pack::Over(bg).convert(packed.as_flattened_mut());
            let code = super::super::p010;
            let [mut a, mut b, mut uv] = [[[0; 2]; W]; 3];
            rgba8_pair_over([&top, &bottom], [&mut a, &mut b], &mut uv, bg, code)?;
            let [mut y0, mut y1, mut chroma] = [[[0; 2]; W]; 3];
            rgba8_pair([&packed[0], &packed[1]], [&mut y0, &mut y1], &mut chroma, code)?;
            assert_eq!([a, b, uv], [y0, y1, chroma]);
        }
        Ok(())
    }

    #[test]
    fn malformed_pairs_leave_every_plane_untouched() {
        let src = [[255u8; 4]; 18];
        for (top, bottom, luma, chroma) in [(17, 17, 17, 17), (18, 16, 18, 18), (18, 18, 17, 18), (18, 18, 18, 16)] {
            let mut a = [[7]; 18];
            let mut b = a;
            let mut uv = a;
            let result = rgba8_pair([&src[..top], &src[..bottom]], [&mut a[..luma], &mut b[..luma]], &mut uv[..chroma], |_| [0]);
            assert!(result.is_err());
            assert_eq!([a, b, uv], [[[7]; 18]; 3]);
        }
    }
}
