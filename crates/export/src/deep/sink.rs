//! CPU Main10. Keep the final geometry and channel selection in the plane writer.

use effectcraft_project::render_queue::{OutputModule, Resize, ResizeQuality};
use effectcraft_raster::yuv::{BLOCK, Planes};
use effectcraft_raster::{Image, whole};
use rayon::prelude::*;
use std::ops::Range;

use super::{limited, unit};

fn over_background(bg: [f32; 3]) -> impl Fn([f32; 4]) -> [f32; 3] {
    move |p| {
        let k = 1.0 - unit(p[3]);
        [0, 1, 2].map(|i| unit(p[i] + bg[i] * k))
    }
}

fn valid(img: &Image, coded: (u32, u32)) -> bool {
    !img.is_empty() && coded.0 != 0 && coded.1 != 0 && (img.width as usize).checked_mul(img.height as usize) == Some(img.data.len())
}

fn axis(origin: i32, src: u32, dst: u32) -> Range<usize> {
    let start = -i64::from(origin);
    let clip = |v: i64| v.clamp(0, i64::from(dst)) as usize;
    clip(start)..clip(start + i64::from(src))
}

/// Alpha-only movies store coverage as grey video. Preserve the three
/// rounded luma products of Source::pack even at a half-code boundary.
/// For finite unit grey the luma error is below 1e-6, so either colour
/// difference is below 0.001 of a code even before subsampling.
pub(crate) fn matte(
    img: &Image,
    resize: Resize,
    edges: (i32, i32, i32, i32),
    visible: (u32, u32),
    coded: (u32, u32),
) -> Option<Planes<u16>> {
    if !valid(img, coded) {
        return None;
    }
    let (top, left, bottom, right) = edges;
    let extent = |side: u32, a, b| (side as i32).saturating_sub(a).saturating_sub(b).max(1) as u32;
    let plan = if resize.enabled && visible != (extent(img.width, left, right), extent(img.height, top, bottom)) {
        if resize.quality != ResizeQuality::High {
            return None;
        }
        Some(crate::pipeline::cropped_bicubic(img, edges, visible)?)
    } else {
        None
    };
    let (w, h) = (coded.0 as usize, coded.1 as usize);
    let mut p = allocate(w, h, 64, 512)?;
    let xs = axis(left, img.width, visible.0.min(coded.0));
    let ys = axis(top, img.height, visible.1.min(coded.1));
    let luma = |a| code(limited([unit(a); 3]).0);
    p.y.par_chunks_exact_mut(w).enumerate().for_each(|(y, row)| {
        if let Some(plan) = &plan {
            let span = plan.active_columns(y);
            let active = span.start.min(w)..span.end.min(w);
            for (x, dst) in active.clone().zip(&mut row[active]) {
                *dst = luma(plan.sample(x, y)[3]);
            }
        } else if ys.contains(&y) && !xs.is_empty() {
            let start = (y as i64 + i64::from(top)) as usize * img.width as usize + (xs.start as i64 + i64::from(left)) as usize;
            for (dst, src) in row[xs.clone()].iter_mut().zip(&img.data[start..start + xs.len()]) {
                *dst = luma(src[3]);
            }
        }
    });
    Some(p)
}

/// Geometry is derived from the actual render, as in Cx::crop_resize. A declined
/// geometry leaves the original image available for that path.
pub(crate) fn main10(img: &Image, bg: [f32; 3], om: &OutputModule, scale: f64, coded: (u32, u32)) -> Option<Planes<u16>> {
    if !valid(img, coded) {
        return None;
    }
    let visible = om.frame_size(img.width, img.height, scale);
    let edges = om.crop.edges(img.width, img.height, scale);
    main10_region(img, bg, om.resize, edges, visible, coded)
}

/// A render clipped before field weaving already has the requested crop.
/// Its visible size still comes from the full composition's output module.
pub(crate) fn main10_region(
    img: &Image,
    bg: [f32; 3],
    resize: Resize,
    edges: (i32, i32, i32, i32),
    (w, h): (u32, u32),
    coded: (u32, u32),
) -> Option<Planes<u16>> {
    if !valid(img, coded) {
        return None;
    }
    let (top, left, _, _) = edges;
    let over = over_background(bg);
    let inside = |x: usize, y: usize| x < w as usize && y < h as usize;
    // Blend only after filtering premultiplied RGBA. Taps outside the
    // crop see transparent black even if the original canvas continues.
    if resize.enabled && (edges != (0, 0, 0, 0) || (w, h) != (img.width, img.height)) {
        if resize.quality != ResizeQuality::High {
            return None;
        }
        let plan = crate::pipeline::cropped_bicubic(img, edges, (w, h))?;
        let active = |row| plan.active_columns(row);
        let margins = Margins::new((w, h), over([0.0; 4]), &active);
        return planes(coded, Some(margins), |x, y| if inside(x, y) { over(plan.sample(x, y)) } else { [0.0; 3] });
    }
    unscaled(img, bg, (left, top), (w, h), coded)
}

/// Source coordinates of visible pixel (0, 0) can be negative when the
/// renderer has already clipped the frame to its real source intersection.
pub(crate) fn unscaled(img: &Image, bg: [f32; 3], (left, top): (i32, i32), (w, h): (u32, u32), coded: (u32, u32)) -> Option<Planes<u16>> {
    if !valid(img, coded) {
        return None;
    }
    let over = over_background(bg);
    let inside = |x: usize, y: usize| x < w as usize && y < h as usize;
    // Most pictures (including positive crops) need no bounds decisions inside a block.
    if left >= 0
        && top >= 0
        && coded.0 <= w
        && coded.1 <= h
        && i64::from(left) + i64::from(coded.0) <= i64::from(img.width)
        && i64::from(top) + i64::from(coded.1) <= i64::from(img.height)
    {
        let stride = img.width as usize;
        let start = top as usize * stride + left as usize;
        return planes(coded, None, |x, y| over(img.data[start + y * stride + x]));
    }
    // Outside the crop is codec black. Outside the source but inside the crop
    // is a transparent pixel, which must show the composition background.
    let columns = axis(left, img.width, w);
    let rows = axis(top, img.height, h);
    let active = |row: usize| if rows.contains(&row) { columns.clone() } else { 0..0 };
    let margins = Margins::new((w, h), over([0.0; 4]), &active);
    planes(coded, Some(margins), |x, y| if inside(x, y) { over(img.get(x as i64 + i64::from(left), y as i64 + i64::from(top))) } else { [0.0; 3] })
}

// The finite unit RGB inputs give nominal Y 64..940 and Cb/Cr 64..960.
// In this domain whole after adding half agrees with sample(code, 1.0)
// and avoids a saturating float-to-word cast per lane on x86-64.
#[inline]
fn code(v: f32) -> u16 {
    whole(v + 0.5) as u16
}

struct Margins<'a> {
    active: &'a (dyn Fn(usize) -> Range<usize> + Sync),
    visible: (usize, usize),
    background: [u16; 3],
}

impl<'a> Margins<'a> {
    fn new((w, h): (u32, u32), rgb: [f32; 3], active: &'a (dyn Fn(usize) -> Range<usize> + Sync)) -> Self {
        let (l, u, v) = limited(rgb);
        // Keep the four-sample summation and rounding of a complete 4:2:0 cell.
        let chroma = |c: f32| code(512.0 + 896.0 * (c + c + c + c) / 4.0);
        Self { active, visible: (w as usize, h as usize), background: [code(l), chroma(u), chroma(v)] }
    }
}

fn allocate(w: usize, h: usize, luma: u16, neutral: u16) -> Option<Planes<u16>> {
    let area = w.checked_mul(h)?;
    if area > isize::MAX as usize / size_of::<u16>() {
        return None;
    }
    let chroma = w.div_ceil(2) * h.div_ceil(2);
    Some(Planes { y: vec![luma; area], u: vec![neutral; chroma], v: vec![neutral; chroma] })
}

fn planes((w, h): (u32, u32), margins: Option<Margins<'_>>, rgb: impl Fn(usize, usize) -> [f32; 3] + Sync) -> Option<Planes<u16>> {
    let (w, h) = (w as usize, h as usize);
    let cw = w.div_ceil(2);
    let mut p = allocate(w, h, 0, 0)?;
    p.y.par_chunks_mut(2 * w).zip(p.u.par_chunks_mut(cw)).zip(p.v.par_chunks_mut(cw)).enumerate().for_each(|(cy, ((ys, us), vs))| {
        let row = 2 * cy;
        let (top, bottom) = ys.split_at_mut(w);
        let full = if bottom.is_empty() { 0 } else { w / BLOCK * BLOCK };
        // A block touching either active row, an odd tail or codec padding
        // uses the original sampler. Transparent margins show the background.
        let clear = margins.as_ref().filter(|m| row + 1 < m.visible.1).map(|m| {
            ((m.active)(row), (m.active)(row + 1), m.visible.0, m.background)
        });
        for x in (0..full).step_by(BLOCK) {
            if let Some((a, b, width, [l, u, v])) = &clear
                && x + BLOCK <= *width
                && (x >= a.end || x + BLOCK <= a.start)
                && (x >= b.end || x + BLOCK <= b.start)
            {
                top[x..x + BLOCK].fill(*l);
                bottom[x..x + BLOCK].fill(*l);
                us[x / 2..(x + BLOCK) / 2].fill(*u);
                vs[x / 2..(x + BLOCK) / 2].fill(*v);
                continue;
            }
            let a = line(&mut top[x..x + BLOCK], |i| rgb(x + i, row));
            let b = line(&mut bottom[x..x + BLOCK], |i| rgb(x + i, row + 1));
            for (dst, t, b) in [(&mut us[x / 2..], &a[0], &b[0]), (&mut vs[x / 2..], &a[1], &b[1])] {
                for (out, (t, b)) in dst.iter_mut().zip(t.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0)) {
                    // Keep the scalar order. A pair of row sums can round differently.
                    *out = code(512.0 + 896.0 * (t[0] + t[1] + b[0] + b[1]) / 4.0);
                }
            }
        }
        // Last partial block or unpaired row. Never count missing neighbours.
        for x in (full..w).step_by(2) {
            let (mut cb, mut cr) = (0.0, 0.0);
            let cols = (w - x).min(2);
            let mut count = 0.0;
            for (dy, dst) in ys.chunks_exact_mut(w).enumerate() {
                for (dx, out) in dst[x..x + cols].iter_mut().enumerate() {
                    let (l, u, v) = limited(rgb(x + dx, row + dy));
                    *out = code(l);
                    cb += u;
                    cr += v;
                    count += 1.0;
                }
            }
            us[x / 2] = code(512.0 + 896.0 * cb / count);
            vs[x / 2] = code(512.0 + 896.0 * cr / count);
        }
    });
    Some(p)
}

#[inline]
fn line(dst: &mut [u16], rgb: impl Fn(usize) -> [f32; 3]) -> [[f32; BLOCK]; 2] {
    let mut chroma = [[0.0; BLOCK]; 2];
    for (i, out) in dst.iter_mut().enumerate() {
        let (l, u, v) = limited(rgb(i));
        *out = code(l);
        chroma[0][i] = u;
        chroma[1][i] = v;
    }
    chroma
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deep::Source;
    use effectcraft_project::render_queue::{AlphaMode, Channels};

    #[test]
    fn matte_luma_matches_the_grey_matrix_including_rounding_ties_and_hidden_colour() {
        // All 16-bit coverages and samples next to every half-code boundary.
        let mut img = Image::new(257, 267);
        let ties = (0..876).flat_map(|i| {
            let a = (i as f32 + 0.5) / 876.0;
            [a.next_down(), a, a.next_up()]
        });
        let values = (0..=65535).map(|i| i as f32 / 65535.0).chain(ties).chain([f32::NAN, -0.1, 1.5]);
        for (p, a) in img.data.iter_mut().zip(values) {
            *p = [3.5, f32::NAN, -1.0, a];
        }
        let staged = img.crop(-1, -3, 259, 271);
        let reference = Source { img: &staged, channels: Channels::Alpha, mode: AlphaMode::Premultiplied, bg: [0.5; 3] };
        for (w, h) in [(259usize, 271usize), (260, 272), (256, 268)] {
            let actual = matte(&img, Resize::default(), (-3, -1, -1, -1), (259, 271), (w as u32, h as u32)).unwrap();
            let mut y = vec![0; w * h];
            let mut u = vec![0; w.div_ceil(2) * h.div_ceil(2)];
            let mut v = u.clone();
            reference.pack::<2, 2>(w, &mut y, &mut u, &mut v);
            assert_eq!((actual.y, actual.u, actual.v), (y, u, v));
        }
    }

    #[test]
    fn unscaled_main10_distinguishes_transparent_margins_from_black_codec_blocks() {
        let img = Image::filled(19, 11, [1.3, 0.3, -0.2, 0.375]);
        let bg = [0.5, 0.75, 0.12];
        let visible = (99, 39);
        for (left, top) in [(-31, -5), (3, -33), (-87, 7), (-116, 0), (0, 11)] {
            let staged = img.crop(i64::from(left), i64::from(top), visible.0, visible.1);
            let reference = Source { img: &staged, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
            for (w, h) in [visible, (96, 38), (128, 42)] {
                let actual = unscaled(&img, bg, (left, top), visible, (w, h)).expect("unscaled Main10");
                let mut y = vec![0; (w * h) as usize];
                let mut u = vec![0; (w.div_ceil(2) * h.div_ceil(2)) as usize];
                let mut v = u.clone();
                reference.pack::<2, 2>(w as usize, &mut y, &mut u, &mut v);
                assert_eq!((actual.y, actual.u, actual.v), (y, u, v));
            }
        }
    }

    #[test]
    fn sparse_main10_matches_scalar_crop_on_odd_cells_and_black_padding() {
        let mut img = Image::new(199, 113);
        let bg = [0.022, 0.251, 0.76];
        // One excluded bright row and column. Retain hidden colour and
        // fractional coverage near both sides of a chroma block boundary.
        for x in 0..img.width {
            img.set(x, 2, [1.0; 4]);
        }
        for y in 0..img.height {
            img.set(6, y, [1.0; 4]);
        }
        img.set(7, 3, [0.1, 0.8, 0.2, 0.4]);
        img.set(25, 49, [0.31, 0.0, 0.0, 0.0]);
        img.set(27, 50, [0.0, 0.05, 1.2, 0.25]);
        img.set(197, 109, [0.7, 0.5, 0.4, 1.0]);
        let (w, h) = (159, 93);
        let resize = Resize { enabled: true, width: w, height: h, lock_aspect: false, quality: ResizeQuality::High };
        let crop = img.crop(7, 3, 191, 107);
        let (sx, sy) = (crop.width as f64 / w as f64, crop.height as f64 / h as f64);
        let mut expected = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let mut p = crop.sample_bicubic((x as f64 + 0.5) * sx, (y as f64 + 0.5) * sy);
                p[3] = p[3].min(1.0);
                expected.set(x, y, p);
            }
        }
        let reference = Source { img: &expected, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
        for (cw, ch) in [(w, h), (w - 1, h - 1), (w + 1, h + 1), (w + 17, h + 3)] {
            let actual = main10_region(&img, bg, resize, (3, 7, 3, 1), (w, h), (cw, ch)).expect("direct planes");
            let mut y = vec![0; (cw * ch) as usize];
            let mut u = vec![0; (cw.div_ceil(2) * ch.div_ceil(2)) as usize];
            let mut v = u.clone();
            reference.pack::<2, 2>(cw as usize, &mut y, &mut u, &mut v);
            assert_eq!((actual.y, actual.u, actual.v), (y, u, v));
        }
    }
}
