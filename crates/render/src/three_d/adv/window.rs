//! Color and depth at output resolution, located in the camera's canvas.
//! Outside the window the software rasterizer wrote transparent black and
//! infinite depth. Keep that exterior implicit through the shutter sum.

use super::{Image, Scene, Target, raster, resolve};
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

    /// A single exposure must copy even signed zero and nonfinite depths
    /// unchanged. A shutter instead sums weighted colors and takes the
    /// nearest depth. Missing poses still count in the caller's weight.
    pub fn write(&self, full: &mut Self, weight: Option<f32>) {
        let (w, stride) = (self.image.width as usize, full.image.width as usize);
        if self.image.is_empty() {
            return;
        }
        let start = self.y as usize * stride;
        let cols = self.x as usize..self.x as usize + w;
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
