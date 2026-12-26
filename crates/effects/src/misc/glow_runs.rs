//! A dim background is often a single value after Glow's bright pass, even
//! though the original varies. Its alpha still participates in the blur.
//! Collapse repeats perpendicular to each pass, never along the running sum.

use effectcraft_raster::{Image, Px, gaussian_blur};
use rayon::prelude::*;

struct Runs {
    // Full height, one column per run. The last cut is the original width.
    blurred: Image,
    cuts: Vec<usize>,
}

fn same(a: Px, b: Px) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

fn repeated(bright: &Image, sx: f64, sy: f64) -> Option<Runs> {
    let (w, h) = (bright.width as usize, bright.height as usize);
    // Leave small and one-axis blurs on the ordinary path. Cap both
    // intermediates before allocating them, even for very wide images.
    if w < 64 || h < 64 || bright.data.len() < 256 * 256 || sx < 1.0 || sy < 1.0 {
        return None;
    }
    let mut starts: Vec<usize> = bright
        .data
        .par_chunks_exact(w)
        .enumerate()
        .filter_map(|(y, row)| {
            let changed = y == 0 || row.iter().zip(&bright.data[(y - 1) * w..]).any(|(&a, &b)| !same(a, b));
            changed.then_some(y)
        })
        .collect();
    if starts.len() > h / 8 {
        return None;
    }

    let mut data = Vec::with_capacity(starts.len() * w);
    for &y in &starts {
        data.extend_from_slice(&bright.data[y * w..(y + 1) * w]);
    }
    let rows = Image { width: bright.width, height: starts.len() as u32, data };
    let horizontal = gaussian_blur(&rows, sx, 0.0, false);
    drop(rows);

    // Test every representative, including alpha and running-sum residue.
    // Two columns identical on these rows are identical after restoring
    // the original row order and multiplicities.
    let mut boundary = vec![false; w];
    boundary[0] = true;
    for row in horizontal.data.chunks_exact(w) {
        for (cut, pair) in boundary[1..].iter_mut().zip(row.windows(2)) {
            *cut |= !same(pair[0], pair[1]);
        }
    }
    let mut cuts: Vec<usize> = boundary.iter().enumerate().filter_map(|(x, &cut)| cut.then_some(x)).collect();
    if cuts.len() > w / 4 {
        return None;
    }
    let mut columns = Image::new(cuts.len() as u32, bright.height);
    starts.push(h);
    for (span, row) in starts.windows(2).zip(horizontal.data.chunks_exact(w)) {
        let dst = &mut columns.data[span[0] * cuts.len()..span[1] * cuts.len()];
        for (p, &x) in dst.iter_mut().zip(&cuts) {
            *p = row[x];
        }
        // Repeat the first restored row, keeping the original y phase of
        // every vertical sum (including its periodic restarts).
        for y in 1..span[1] - span[0] {
            dst.copy_within(..cuts.len(), y * cuts.len());
        }
    }
    drop(horizontal);
    cuts.push(w);
    Some(Runs { blurred: gaussian_blur(&columns, 0.0, sy, false), cuts })
}

/// Apply the same pointwise blend on each original pixel. Expand only
/// while consuming the filtered values, with no full-sized blur result.
pub(super) fn composite(original: &mut Image, bright: &Image, sx: f64, sy: f64, blend: impl Fn(&mut Px, &Px) + Sync + Send) {
    let Some(Runs { blurred, cuts }) = repeated(bright, sx, sy) else {
        let blurred = gaussian_blur(bright, sx, sy, false);
        original.data.par_iter_mut().zip(blurred.data.par_iter()).for_each(|(o, g)| blend(o, g));
        return;
    };
    original.data.par_chunks_mut(original.width as usize).zip(blurred.data.par_chunks(blurred.width as usize)).for_each(|(row, values)| {
        for (xs, g) in cuts.windows(2).zip(values) {
            for o in &mut row[xs[0]..xs[1]] {
                blend(o, g);
            }
        }
    });
}
