//! Unseeded radial blur. Every pixel uses the same ordered set of poses.

use std::ops::Range;

use rayon::prelude::*;

use super::{RADIAL_BLUR_SAMPLES, radial_blur_spin_degrees, radial_blur_zoom_scale};
use crate::Image;

#[derive(Clone, Copy)]
enum Pose {
    Spin(f64, f64),
    Zoom(f64),
}

struct Grid {
    center: (f64, f64),
    max: (f64, f64),
}

impl Grid {
    #[inline]
    fn sample_at(&self, pose: Pose, x: usize, y: usize) -> (f64, f64) {
        let (cx, cy) = self.center;
        let (vx, vy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
        let (sx, sy) = match pose {
            Pose::Zoom(k) => (cx + vx * k, cy + vy * k),
            Pose::Spin(s, c) => (cx + vx * c - vy * s, cy + vx * s + vy * c),
        };
        // Samples outside the picture repeat its edge (cases 713, 829).
        (sx.clamp(0.5, self.max.0), sy.clamp(0.5, self.max.1))
    }

    /// At a fixed pose and row, both coordinates are monotone in x, even
    /// after edge repetition. Keep the intersection of their bilinear supports.
    fn columns(&self, pose: Pose, y: usize, width: usize, [x0, y0, x1, y1]: [u32; 4]) -> Range<usize> {
        let xs = clip_axis(0..width, y0, y1, |x| self.sample_at(pose, x, y).1);
        clip_axis(xs, x0, x1, |x| self.sample_at(pose, x, y).0)
    }
}

/// Search actual sample positions instead of dividing by a tiny rotation
/// coefficient. A zero zoom scale or a clamped edge can make a whole row constant.
fn clip_axis(mut cols: Range<usize>, start: u32, end: u32, coordinate: impl Fn(usize) -> f64) -> Range<usize> {
    if cols.is_empty() {
        return cols;
    }
    // The two taps are floor(p - 0.5) and its successor. Include a neighbour
    // even at zero weight because it can contain NaN.
    let tap = |x| coordinate(x) - 0.5;
    let (first, last) = (tap(cols.start), tap(cols.end - 1));
    if !first.is_finite() || !last.is_finite() {
        return cols;
    }
    let (lo, hi) = (f64::from(start) - 1.0, f64::from(end));
    let before = |p: f64| if first <= last { p < lo } else { p >= hi };
    let after = |p: f64| if first <= last { p >= hi } else { p < lo };
    if before(last) || after(first) {
        return 0..0;
    }
    if before(first) {
        cols.start = partition(cols.clone(), |x| before(tap(x)));
    }
    if after(last) {
        cols.end = partition(cols.clone(), |x| !after(tap(x)));
    }
    cols
}

fn partition(mut cols: Range<usize>, left: impl Fn(usize) -> bool) -> usize {
    while cols.start < cols.end {
        let mid = cols.start + cols.len() / 2;
        if left(mid) {
            cols.start = mid + 1;
        } else {
            cols.end = mid;
        }
    }
    cols.start
}

fn sparse(img: &Image, grid: &Grid, poses: &[Pose; RADIAL_BLUR_SAMPLES], bounds: [u32; 4], out: &mut Image) {
    out.rows_mut().for_each(|(y, row)| {
        let (mut left, mut right) = (row.len(), 0);
        for &pose in poses {
            let cols = grid.columns(pose, y, row.len(), bounds);
            if cols.is_empty() {
                continue;
            }
            left = left.min(cols.start);
            right = right.max(cols.end);
            for (x, acc) in cols.clone().zip(&mut row[cols]) {
                let (sx, sy) = grid.sample_at(pose, x, y);
                let p = img.sample_bilinear(sx, sy);
                for ch in 0..4 {
                    acc[ch] += p[ch];
                }
            }
        }
        if left < right {
            for px in &mut row[left..right] {
                *px = px.map(|v| v / RADIAL_BLUR_SAMPLES as f32);
            }
        }
    });
}

/// Radial blur around `center`: spin (degrees) or zoom (`amount` as a fraction of distance).
pub fn radial_blur(img: &Image, center: (f64, f64), amount: f64, zoom: bool) -> Image {
    if amount.abs() < 1e-6 || img.is_empty() {
        return img.clone();
    }
    let poses: [Pose; RADIAL_BLUR_SAMPLES] = std::array::from_fn(|i| {
        if zoom {
            Pose::Zoom(radial_blur_zoom_scale(i, amount))
        } else {
            let (s, c) = radial_blur_spin_degrees(i, amount).to_radians().sin_cos();
            Pose::Spin(s, c)
        }
    });
    let grid = Grid { center, max: (f64::from(img.width) - 0.5, f64::from(img.height) - 0.5) };
    let mut out = Image::new(img.width, img.height);
    // Narrow rows have little work to amortize the two crossing searches.
    if img.width >= 32 && amount.is_finite() && center.0.is_finite() && center.1.is_finite() {
        let bounds @ [x0, y0, x1, y1] = img.drawn_rect();
        if x0 == x1 || y0 == y1 {
            return out;
        }
        if u64::from(x1 - x0) * u64::from(y1 - y0) <= img.data.len() as u64 / 4 {
            sparse(img, &grid, &poses, bounds, &mut out);
            return out;
        }
    }
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 4];
            for &pose in &poses {
                let (sx, sy) = grid.sample_at(pose, x, y);
                let p = img.sample_bilinear(sx, sy);
                for ch in 0..4 {
                    acc[ch] += p[ch];
                }
            }
            *px = acc.map(|v| v / RADIAL_BLUR_SAMPLES as f32);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original full loop, with each pose calculated independently at every pixel.
    fn reference(img: &Image, center: (f64, f64), amount: f64, zoom: bool) -> Image {
        if amount.abs() < 1e-6 {
            return img.clone();
        }
        let n = RADIAL_BLUR_SAMPLES;
        let mut out = Image::new(img.width, img.height);
        out.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let (vx, vy) = (x as f64 + 0.5 - center.0, y as f64 + 0.5 - center.1);
                let mut acc = [0.0f32; 4];
                for i in 0..n {
                    let (sx, sy) = if zoom {
                        let k = radial_blur_zoom_scale(i, amount);
                        (center.0 + vx * k, center.1 + vy * k)
                    } else {
                        let (s, c) = radial_blur_spin_degrees(i, amount).to_radians().sin_cos();
                        (center.0 + vx * c - vy * s, center.1 + vx * s + vy * c)
                    };
                    // Samples outside the image repeat its edge: After Effects' Radial Blur keeps a
                    // layer's edges (cases 713, 829) instead of fading them toward transparency.
                    let p = img.sample_bilinear(sx.clamp(0.5, (img.width as f64 - 0.5).max(0.5)), sy.clamp(0.5, (img.height as f64 - 0.5).max(0.5)));
                    for ch in 0..4 {
                        acc[ch] += p[ch];
                    }
                }
                *px = acc.map(|v| v / n as f32);
            }
        });
        out
    }

    fn compare(img: &Image, center: (f64, f64), amount: f64, zoom: bool) {
        let got = radial_blur(img, center, amount, zoom);
        let want = reference(img, center, amount, zoom);
        assert_eq!((got.width, got.height), (want.width, want.height));
        for (i, (a, b)) in got.data.iter().flatten().zip(want.data.iter().flatten()).enumerate() {
            assert!(a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()), "channel {i} at {center:?}, amount {amount}, zoom {zoom}");
        }
    }

    #[test]
    fn sparse_spins_and_zooms_keep_repeated_edges_and_zero_scale_samples() {
        for (x, y) in [(0, 0), (25, 14), (49, 28)] {
            let mut img = Image::new(53, 31);
            img.set(x, y, [0.75, -0.5, 1.0, 0.0]);
            img.set(x + 1, y + 1, [0.0, f32::NAN, 0.25, 0.5]);
            img.set(x + 3, y + 2, [0.0, 0.0, 0.0, 1e-9]);
            let center = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            compare(&img, center, 2.0, true);
            compare(&img, center, -10.0, true);
            compare(&img, (14.75, 29.125), 180.0, false);
            compare(&img, (-43.25, 61.75), -359.999999, false);
            compare(&img, (1e120, -1e120), 90.0, false);
        }
    }

    #[test]
    fn a_sparse_rotation_keeps_every_contributing_tap_and_skips_clear_columns() {
        let grid = Grid { center: (100.5, 53.5), max: (200.5, 106.5) };
        let pose = Pose::Spin(0.6, 0.8);
        let mut img = Image::new(201, 107);
        img.set(100, 53, [1.0; 4]);
        let cols = grid.columns(pose, 53, img.width as usize, img.drawn_rect());
        assert!(cols.len() < img.width as usize / 2);
        for x in 0..img.width as usize {
            let (sx, sy) = grid.sample_at(pose, x, 53);
            if img.sample_bilinear(sx, sy)[3] != 0.0 {
                assert!(cols.contains(&x));
            }
        }
    }

    #[test]
    fn a_small_card_on_an_odd_uhd_grid_does_not_visit_the_whole_spin() {
        // Count the exact sample ranges without allocating a UHD picture.
        let (w, h) = (3841, 2161);
        let grid = Grid { center: (1920.5, 1080.5), max: (w as f64 - 0.5, h as f64 - 0.5) };
        let bounds = [1860, 1035, 1980, 1125];
        let mut visited = 0;
        for i in 0..RADIAL_BLUR_SAMPLES {
            let (s, c) = radial_blur_spin_degrees(i, 360.0).to_radians().sin_cos();
            for y in 0..h {
                let cols = grid.columns(Pose::Spin(s, c), y, w, bounds);
                if y == 1080 {
                    assert!(cols.contains(&1920));
                }
                visited += cols.len();
            }
        }
        assert!(visited < w * h * RADIAL_BLUR_SAMPLES / 10);
    }

    #[test]
    fn odd_dense_spins_and_zooms_keep_the_original_sample_order() {
        let mut img = Image::new(33, 17);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = (i * 37 % 101) as f32 / 71.0;
            *p = [v, -v, 0.5, 1.0];
        }
        for (amount, zoom) in [(180.0, false), (-357.5, false), (0.35, true), (10.0, true)] {
            compare(&img, (11.5, 17.875), amount, zoom);
        }
    }
}
