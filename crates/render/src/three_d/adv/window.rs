//! Color and depth at output resolution, located in the camera's canvas.
//! Outside the window the software rasterizer wrote transparent black and
//! infinite depth. Keep that exterior implicit through the shutter sum.

use super::{Image, Scene, Target, raster, resolve};
use crate::color::{PxRect, Region};
use rayon::prelude::*;

pub(super) struct Resolved {
    pub image: Image,
    pub depth: Vec<f32>,
    pub x: u32,
    pub y: u32,
}

impl Resolved {
    pub fn whole((image, depth): (Image, Vec<f32>)) -> Self {
        Self { image, depth, x: 0, y: 0 }
    }

    pub fn clear((w, h): (u32, u32)) -> Self {
        let image = Image::new(w, h);
        let depth = vec![f32::INFINITY; image.data.len()];
        Self::whole((image, depth))
    }

    pub fn raster(s: &Scene, device: Option<Target>) -> Self {
        let k = s.ssaa.max(1);
        let (target, x, y) = device.map_or_else(|| raster::render_window(s), |t| (t, 0, 0));
        if target.width == 0 || target.height == 0 {
            return Self::clear((0, 0));
        }
        let (image, depth) = resolve(&target, k);
        Self { image, depth, x: x / k, y: y / k }
    }

    pub fn expand(self, out: (u32, u32)) -> Self {
        if (self.image.width, self.image.height) == out {
            return self;
        }
        let mut full = Self::clear(out);
        self.write(&mut full, None);
        full
    }

    pub fn landing(self) -> (Image, u32, u32) {
        (self.image, self.x, self.y)
    }

    fn rect(&self) -> PxRect {
        PxRect { x0: self.x, y0: self.y, x1: self.x + self.image.width, y1: self.y + self.image.height }
    }

    /// On a fresh canvas the transparent exterior stays +0. On a previous
    /// backdrop it still participates in source-over (including signed zero
    /// and nonfinite values). Synthesize that source without padding depth.
    pub fn over(&self, canvas: &mut Image, blank: bool) -> Region {
        let r = self.rect();
        let (top, bottom) = if blank { (r.y0, r.y1) } else { (0, canvas.height) };
        let over = |d: &mut [f32; 4], s: [f32; 4]| {
            let k = 1.0 - s[3];
            *d = [s[0] + d[0] * k, s[1] + d[1] * k, s[2] + d[2] * k, s[3] + d[3] * k];
        };
        canvas.rows_mut().skip(top as usize).take((bottom - top) as usize).for_each(|(y, row)| {
            if !(r.y0..r.y1).contains(&(y as u32)) {
                for p in row {
                    over(p, [0.0; 4]);
                }
                return;
            }
            let w = self.image.width as usize;
            let start = (y - r.y0 as usize) * w;
            let (left, rest) = row.split_at_mut(r.x0 as usize);
            let (dest, right) = rest.split_at_mut(w);
            if !blank {
                for p in left.iter_mut().chain(right) {
                    over(p, [0.0; 4]);
                }
            }
            for (p, s) in dest.iter_mut().zip(&self.image.data[start..start + w]) {
                over(p, *s);
            }
        });
        if !blank { Region::Full } else if self.image.is_empty() { Region::Empty } else { Region::Rect(r) }
    }

    /// Both pictures have independent origins. The missing depth outside
    /// either window is infinity and can never satisfy the nearer test.
    pub fn occlude(&mut self, main: &Self) {
        let overlap = self.rect().intersect(main.rect());
        if overlap.x0 == overlap.x1 || overlap.y0 == overlap.y1 {
            return;
        }
        let (left, top) = ((overlap.x0 - self.x) as usize, (overlap.y0 - self.y) as usize);
        let (w, h) = ((overlap.x1 - overlap.x0) as usize, (overlap.y1 - overlap.y0) as usize);
        let stride = self.image.width as usize;
        let base = (overlap.y0 - main.y) as usize * main.image.width as usize + (overlap.x0 - main.x) as usize;
        self.image.rows_mut().zip(self.depth.par_chunks(stride)).skip(top).take(h).for_each(|((j, row), depth)| {
            let start = base + (j - top) * main.image.width as usize;
            for (i, (p, z)) in row[left..left + w].iter_mut().zip(&depth[left..]).enumerate() {
                if main.depth[start + i] < *z - 0.01 * z.abs().max(1.0) {
                    let k = 1.0 - main.image.data[start + i][3].clamp(0.0, 1.0);
                    for c in p.iter_mut() {
                        *c *= k;
                    }
                }
            }
        });
    }

    /// Grow only when a shutter pose crosses the saved bounds. Keep
    /// previously accumulated floats unchanged when the origin moves.
    pub fn accumulate(&mut self, pose: &Self, out: (u32, u32), weight: f32) {
        if pose.image.is_empty() {
            return;
        }
        let (x, w) = grow_axis(self.x, self.image.width, pose.x, pose.image.width, out.0);
        let (y, h) = grow_axis(self.y, self.image.height, pose.y, pose.image.height, out.1);
        if (w, h) != (self.image.width, self.image.height) {
            // Bound the old storage still live during a later growth.
            let mut next = if u64::from(w) * u64::from(h) > u64::from(out.0) * u64::from(out.1) / 4 {
                Self::clear(out)
            } else {
                Self { x, y, ..Self::clear((w, h)) }
            };
            self.write(&mut next, None);
            *self = next;
        }
        pose.write(self, Some(weight));
    }

    /// A single exposure must copy even signed zero and nonfinite depths
    /// unchanged. A shutter instead sums weighted colors and takes the
    /// nearest depth. Missing poses still count in the caller's weight.
    fn write(&self, full: &mut Self, weight: Option<f32>) {
        let (w, stride) = (self.image.width as usize, full.image.width as usize);
        if self.image.is_empty() {
            return;
        }
        let start = (self.y - full.y) as usize * stride;
        let left = (self.x - full.x) as usize;
        let cols = left..left + w;
        full.image.data[start..]
            .par_chunks_mut(stride)
            .zip(full.depth[start..].par_chunks_mut(stride))
            .zip(self.image.data.par_chunks(w).zip(self.depth.par_chunks(w)))
            .for_each(|((row, depths), (source, z))| {
                let (dest, nearest) = (&mut row[cols.clone()], &mut depths[cols.clone()]);
                if let Some(k) = weight {
                    for (a, p) in dest.iter_mut().zip(source) {
                        for c in 0..4 {
                            a[c] += p[c] * k;
                        }
                    }
                    for (a, b) in nearest.iter_mut().zip(z) {
                        *a = a.min(*b);
                    }
                } else {
                    dest.copy_from_slice(source);
                    nearest.copy_from_slice(z);
                }
            });
    }
}

/// Double a crossed axis so a one-pixel pan does not copy the sum once
/// per pose. Centre spare capacity around the union, inside the canvas.
fn grow_axis(start: u32, len: u32, other: u32, span: u32, limit: u32) -> (u32, u32) {
    if len == 0 {
        return (other, span);
    }
    let lo = start.min(other);
    let hi = (start + len).max(other + span);
    let needed = hi - lo;
    if needed == len {
        return (start, len);
    }
    let size = needed.max(len.saturating_mul(2)).min(limit);
    (lo.saturating_sub((size - needed) / 2).min(limit - size), size)
}
