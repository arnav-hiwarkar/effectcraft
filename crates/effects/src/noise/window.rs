//! Softened procedural grain for an adjustment window. Each running sum
//! starts at the same sample as in the full-frame filter, including its
//! repeated edge. Only the unobserved suffix can be dropped.

use rayon::prelude::*;

use super::GrainLook;
use crate::AdjustmentWindow;
use crate::util::{Plane, box_radii, box_row};

struct Axis {
    start: usize,
    count: usize,
    radii: Vec<usize>,
}

impl Axis {
    fn new(start: u32, len: usize, bound: u32, sigma: f64) -> Option<Self> {
        let start = start as usize;
        let end = start.checked_add(len)?;
        if len == 0 || end > bound as usize {
            return None;
        }
        let mut radii = if sigma > 0.05 { box_radii(sigma, 3) } else { Vec::new() };
        radii.retain(|&r| r != 0);
        let count = radii.iter().fold(end, |n, &r| n.saturating_add(r)).min(bound as usize);
        Some(Self { start, count, radii })
    }

    // For a filtered line, produce every preceding sample to retain the
    // exact f64 running sums and the f32 rounding after each pass.
    fn write(&self, dst: &mut [f32], scratch: &mut (Vec<f32>, Vec<f32>), sample: impl Fn(usize) -> f32) {
        if self.radii.is_empty() {
            for (i, v) in dst.iter_mut().enumerate() {
                *v = sample(self.start + i);
            }
            return;
        }
        let (src, tmp) = scratch;
        src.clear();
        src.extend((0..self.count).map(sample));
        tmp.resize(self.count, 0.0);
        for &r in &self.radii {
            box_row(src, tmp, r);
            std::mem::swap(src, tmp);
        }
        dst.copy_from_slice(&src[self.start..self.start + dst.len()]);
    }
}

impl GrainLook {
    pub(super) fn window_planes(&self, window: AdjustmentWindow, w: usize, h: usize, size: f32, scale: f64) -> Option<Vec<Plane>> {
        let (sx, sy) = Self::smoothing(self.softness, self.aspect, scale)?;
        let x = Axis::new(window.x, w, window.canvas_width, sx)?;
        let y = Axis::new(window.y, h, window.canvas_height, sy)?;
        let vertical = !y.radii.is_empty();
        let (first, rows) = if vertical { (0, y.count) } else { (y.start, h) };
        let max_values = isize::MAX as usize / size_of::<f32>();
        if x.count > max_values || w.checked_mul(rows)? > max_values {
            return None;
        }
        let channel = |k| {
            // Only columns consumed by the vertical filter survive the row pass.
            let mut horizontal = Plane::new(w, rows);
            horizontal.data.par_chunks_mut(w).enumerate().for_each_init(Default::default, |scratch, (j, row)| {
                x.write(row, scratch, |i| self.noise_at(k, size, 101, i, first + j));
            });
            if !vertical {
                return horizontal;
            }
            let mut columns = Plane::new(h, w);
            columns.data.par_chunks_mut(h).enumerate().for_each_init(Default::default, |scratch, (i, col)| {
                y.write(col, scratch, |j| horizontal.get(i, j));
            });
            columns.transpose()
        };
        let channels = if self.mono { 1 } else { 3 };
        Some((0..channels).map(channel).collect())
    }
}
