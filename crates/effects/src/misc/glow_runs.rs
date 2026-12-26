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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::misc::{glow_bright_channel, glow_sigma};
    use crate::{EffectEnv, num, run_fx};
    use effectcraft_keyframe::Value;

    #[test]
    fn dim_opaque_footage_retains_the_dark_halo_and_a_single_bright_pixel() {
        // Different original rows, identical after threshold except for
        // the pulse. The dim background's blurred alpha is still visible.
        let mut source = Image::new(1025, 137);
        for y in 0..source.height {
            for x in 0..source.width {
                let v = ((x + 3 * y) % 53) as f32 / 100.0;
                source.set(x, y, [v, 0.2, 0.1, 1.0]);
            }
        }
        source.set(813, 93, [1.25, 0.75, 0.0, 1.0]);
        let mut bright = source.padded(17);
        for p in &mut bright.data {
            let [r, g, b, a] = *p;
            *p = [glow_bright_channel(r, 0.6), glow_bright_channel(g, 0.6), glow_bright_channel(b, 0.6), a];
        }
        let sigma = glow_sigma(10.0);
        assert!(repeated(&bright, sigma, sigma).is_some());
        let expected = gaussian_blur(&bright, sigma, sigma, false);
        let settings = [("threshold", num(60.0)), ("radius", num(10.0)), ("operation", Value::Enum(2))];
        let result = run_fx("ec.stylize.glow", &settings, source, 0.0, EffectEnv::default());
        assert_eq!((result.img.width, result.img.height), (expected.width, expected.height));
        assert!(result.img.get(16, 80)[3] > 0.0);
        for (actual, mut want) in result.img.data.into_iter().zip(expected.data) {
            want[3] = want[3].clamp(0.0, 1.0);
            assert!(same(actual, want), "{actual:?} vs {want:?}");
        }
    }

    #[test]
    fn repeated_lines_preserve_phase_edges_and_low_alpha() {
        let mut bright = Image::new(1027, 259);
        for y in 31..97 {
            bright.set(0, y, [0.5, 0.0, 0.0, 0.25]);
            bright.set(1026, y, [0.0, 1.25, 0.0, 0.75]);
        }
        bright.set(613, 96, [0.0, 0.0, 0.0, 1e-9]);
        bright.set(613, 97, [0.0, 0.0, 0.0, 2e-9]);
        bright.set(0, 258, [0.0, 0.0, 1.0, 1.0]);
        for (sx, sy) in [(2.25, 5.5), (8.25, 15.5)] {
            let runs = repeated(&bright, sx, sy).unwrap();
            assert!(runs.blurred.width < bright.width);
            let expected = gaussian_blur(&bright, sx, sy, false);
            let mut actual = Image::new(bright.width, bright.height);
            composite(&mut actual, &bright, sx, sy, |o, g| *o = *g);
            for (i, (a, b)) in actual.data.into_iter().zip(expected.data).enumerate() {
                assert!(same(a, b), "sample {i}: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn reject_changes_at_the_last_column_or_across_an_entire_row() {
        let mut bright = Image::new(385, 257);
        for y in 0..bright.height {
            bright.set(384, y, [0.0, 0.0, 0.0, y as f32 / 256.0]);
        }
        assert!(repeated(&bright, 3.0, 3.0).is_none());
        bright.data.fill([0.0; 4]);
        for x in 0..bright.width {
            bright.set(x, 101, [x as f32, 0.0, 0.0, 1.0]);
        }
        assert!(repeated(&bright, 3.0, 3.0).is_none());
    }
}
