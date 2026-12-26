//! CPU RGB Main10. Keep the final geometry and background composite in the plane writer.

use effectcraft_project::render_queue::{OutputModule, Resize, ResizeQuality};
use effectcraft_raster::yuv::{BLOCK, Planes};
use effectcraft_raster::{Image, whole};
use rayon::prelude::*;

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
        let sample = crate::pipeline::cropped_bicubic(img, edges, (w, h))?;
        return planes(coded, |x, y| if inside(x, y) { over(sample(x, y)) } else { [0.0; 3] });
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
        return planes(coded, |x, y| over(img.data[start + y * stride + x]));
    }
    // Outside the crop is codec black. Outside the source but inside the crop
    // is a transparent pixel, which must show the composition background.
    planes(coded, |x, y| if inside(x, y) { over(img.get(x as i64 + i64::from(left), y as i64 + i64::from(top))) } else { [0.0; 3] })
}

// The finite unit RGB inputs give nominal Y 64..940 and Cb/Cr 64..960.
// In this domain whole after adding half agrees with sample(code, 1.0)
// and avoids a saturating float-to-word cast per lane on x86-64.
#[inline]
fn code(v: f32) -> u16 {
    whole(v + 0.5) as u16
}

fn planes((w, h): (u32, u32), rgb: impl Fn(usize, usize) -> [f32; 3] + Sync) -> Option<Planes<u16>> {
    let (w, h) = (w as usize, h as usize);
    let cw = w.div_ceil(2);
    let area = w.checked_mul(h)?;
    if area > isize::MAX as usize / size_of::<u16>() {
        return None;
    }
    let chroma = cw * h.div_ceil(2);
    let mut p = Planes { y: vec![0; area], u: vec![0; chroma], v: vec![0; chroma] };
    p.y.par_chunks_mut(2 * w).zip(p.u.par_chunks_mut(cw)).zip(p.v.par_chunks_mut(cw)).enumerate().for_each(|(cy, ((ys, us), vs))| {
        let row = 2 * cy;
        let (top, bottom) = ys.split_at_mut(w);
        let full = if bottom.is_empty() { 0 } else { w / BLOCK * BLOCK };
        for x in (0..full).step_by(BLOCK) {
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
