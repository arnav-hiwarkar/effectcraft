//! Unseeded radial blur. Every pixel uses the same ordered set of poses.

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
