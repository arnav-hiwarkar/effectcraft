//! Crop the box-filter work for shutters showing small parts of one or more levels.

use super::{Image, Landing, Mat3, WarpSource, half, half_region, is_whole_shift, row_start, union};

impl WarpSource<'_> {
    /// Private to these poses. Unrequested depths are empty and zeros outside
    /// a tap union aren't valid for another placement. Never cache this source.
    pub(super) fn shutter_source<'a>(&self, poses: impl Iterator<Item = (usize, &'a Mat3, &'a Landing)>) -> Option<Self> {
        if !self.reduced.is_empty() || self.src.data.len() < 64 * 1024 {
            return None;
        }
        let mut windows = Vec::new();
        for (depth, inv, at) in poses {
            if depth == 0 {
                continue;
            }
            if is_whole_shift(inv) {
                return None;
            }
            let factor = 1u32.checked_shl(depth as u32)?;
            let (w, h) = (self.src.width.div_ceil(factor), self.src.height.div_ceil(factor));
            if windows.len() < depth {
                windows.resize(depth, [0; 4]);
            }
            windows[depth - 1] = union(windows[depth - 1], taps(inv, at, w, h)?);
        }
        if windows.is_empty() {
            return None;
        }

        // Count shared poses once, but charge overlapping patches at different
        // depths separately. Bail before doing any work if a full pyramid wins.
        let (w, h) = (self.src.width.div_ceil(2), self.src.height.div_ceil(2));
        let mut budget = u64::from(w) * u64::from(h) / 4;
        for (i, bounds) in windows.iter().enumerate() {
            let [x, y, right, bottom] = bounds.map(|v| v as u32);
            let width = (right << i).min(w) - (x << i);
            let height = (bottom << i).min(h) - (y << i);
            budget = budget.checked_sub(u64::from(width) * u64::from(height))?;
        }
        let mut source = Self::new(self.src);
        for (i, bounds) in windows.into_iter().enumerate() {
            let [left, top, right, bottom] = bounds.map(|v| v as u32);
            let image = if left < right {
                // Each final texel consumes an aligned 2^i square in level
                // one. Only the true right/bottom edges can shorten the square,
                // so later local halvings replicate exactly the same odd edges.
                let (x, y) = (left << i, top << i);
                let mut patch = half_region(self.src, x, y, (right << i).min(w) - x, (bottom << i).min(h) - y);
                for _ in 0..i {
                    patch = half(&patch);
                }
                // Preserve global tap indices and floating-point step order.
                let mut level = Image::new(w.div_ceil(1 << i), h.div_ceil(1 << i));
                for (j, row) in patch.data.chunks_exact(patch.width as usize).enumerate() {
                    let start = (top as usize + j) * level.width as usize + left as usize;
                    level.data[start..start + row.len()].copy_from_slice(row);
                }
                level
            } else {
                Image::default()
            };
            source.reduced.push((image, None));
        }
        Some(source)
    }
}

// The affine sampler is monotone in each destination axis. Evaluate the
// inclusive corners in exactly Line::place order, counting from the original
// landing even after clip and row tightening. Cubic uses floor(p - .5) - 1
// through floor(p - .5) + 2, enclosing the other filters too.
fn taps(inv: &Mat3, at: &Landing, w: u32, h: u32) -> Option<[usize; 4]> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for y in [at.y.start, at.y.end - 1] {
        let start = row_start(inv, at.x.start, y);
        for x in [at.cols.start, at.cols.end - 1] {
            let i = (x - at.x.start) as f64;
            for (axis, p) in [start.x + inv.0[0][0] * i, start.y + inv.0[1][0] * i].into_iter().enumerate() {
                if !p.is_finite() {
                    return None;
                }
                let base = (p - 0.5).floor();
                lo[axis] = lo[axis].min(base - 1.0);
                hi[axis] = hi[axis].max(base + 3.0);
            }
        }
    }
    let clip = |p: f64, limit: u32| p.clamp(0.0, f64::from(limit)) as usize;
    let rect = [clip(lo[0], w), clip(lo[1], h), clip(hi[0], w), clip(hi[1], h)];
    (rect[0] < rect[2] && rect[1] < rect[3]).then_some(rect)
}
