//! A window of a reduced source for affine landings. Keep the original
//! dimensions for span clipping and the original inverse for every sample.
//! Only the final array lookup lives in a smaller coordinate system.

use super::{ClearTiles, Image, Landing, LocalLevel, Mat3, Rect, Sampling, ShutterPose, Vec2, half, half_region, is_whole_shift, vec2};

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub size: (u32, u32),
    pub origin: Vec2,
}

// Keep these operations in the same order in the planner and sampler.
// Reassociating the two x terms can move nearest taps across an edge.
#[inline(always)]
pub(super) fn start(inv: &Mat3, x: usize, y: usize) -> Vec2 {
    let m = &inv.0;
    let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
    vec2(m[0][0] * fx + m[0][1] * fy + m[0][2], m[1][0] * fx + m[1][1] * fy + m[1][2])
}

#[inline(always)]
pub(super) fn point(start: Vec2, step: Vec2, i: usize) -> Vec2 {
    vec2(start.x + step.x * i as f64, start.y + step.y * i as f64)
}

/// Include the four *sample centres*, not the geometric edges of the layer.
/// Each rounded multiply/add is monotone along either axis. Thus, even for
/// reflections and near-quarter turns, the extrema occur at endpoints.
fn include(bounds: &mut Rect, inv: &Mat3, at: &Landing) -> Option<()> {
    if !inv.is_affine() || is_whole_shift(inv) || at.y.is_empty() || at.cols.is_empty() {
        return None;
    }
    let step = vec2(inv.0[0][0], inv.0[1][0]);
    for y in [at.y.start, at.y.end - 1] {
        let first = start(inv, at.x.start, y);
        for x in [at.cols.start, at.cols.end - 1] {
            let p = point(first, step, x.checked_sub(at.x.start)?);
            if !p.x.is_finite() || !p.y.is_finite() {
                return None;
            }
            bounds.include(p);
        }
    }
    Some(())
}

struct Reduction {
    window: Window,
    first: [u32; 4],
    depth: usize,
}

impl Reduction {
    fn render(self, src: &Image) -> (Image, Window) {
        let [left, top, width, height] = self.first;
        let mut img = half_region(src, left, top, width, height);
        for _ in 1..self.depth {
            img = half(&img);
        }
        (img, self.window)
    }
}

/// One shared reduction for a clipped draw at one depth.
pub(super) fn reduce<'a>(src: &Image, poses: impl Iterator<Item = (usize, &'a Mat3, &'a Landing)>) -> Option<(Image, Window)> {
    Some(plan(src, poses)?.render(src))
}

/// Budget *all* reductions before filtering. Charge overlapping source
/// windows separately at each depth, but repeated poses at a depth only once.
pub(super) fn levels(src: &Image, poses: &[ShutterPose], sampling: Sampling) -> Option<Vec<Option<LocalLevel>>> {
    let last = poses.iter().map(|p| p.depth).max()?;
    // A shallow zoom spanning the first halving retains the common pyramid.
    // Its first reduced level is also the input for all deeper poses.
    if last == 0 || (last > 1 && poses.iter().any(|p| p.depth == 1)) {
        return None;
    }
    let mut budget = u64::from(src.width.div_ceil(2)) * u64::from(src.height.div_ceil(2)) / 4;
    let mut plans = Vec::with_capacity(last);
    for depth in 1..=last {
        let mut group = poses.iter().filter(|p| p.depth == depth).peekable();
        if group.peek().is_none() {
            continue;
        }
        let reduction = plan(src, group.map(|p| (depth, &p.inv, &p.at)))?;
        let [_, _, w, h] = reduction.first;
        budget = budget.checked_sub(u64::from(w) * u64::from(h))?;
        plans.push(reduction);
    }
    let mut levels = Vec::with_capacity(last + 1);
    levels.resize_with(last + 1, || None);
    for reduction in plans {
        let depth = reduction.depth;
        let (img, window) = reduction.render(src);
        let clear = poses.iter().any(|p| p.depth == depth && p.skip_clear).then(|| ClearTiles::for_filter(&img, sampling));
        levels[depth] = Some(LocalLevel { img, window, clear });
    }
    Some(levels)
}

fn plan<'a>(src: &Image, poses: impl Iterator<Item = (usize, &'a Mat3, &'a Landing)>) -> Option<Reduction> {
    if src.data.len() < 64 * 1024 {
        return None;
    }
    let mut bounds = Rect::EMPTY;
    let mut level = None;
    for (depth, inv, at) in poses {
        if depth == 0 || *level.get_or_insert(depth) != depth {
            return None;
        }
        include(&mut bounds, inv, at)?;
    }
    let depth = level?;
    let factor = 1_u64.checked_shl(u32::try_from(depth).ok()?)?;
    // A cubic sample reads floor(center - 0.5) - 1 through +2.
    // Round out with one spare texel. At an interior origin all relevant
    // coordinates exceed it, so subtracting this integer after stepping
    // preserves their fractional bits. At the image edge the origin is zero.
    let axis = |n: u32, lo: f64, hi: f64| {
        let end = u64::from(n).div_ceil(factor);
        let first = (lo.floor() as u64).saturating_sub(3).min(end);
        let last = (hi.ceil() as u64).saturating_add(3).min(end);
        if first >= last {
            return None;
        }
        // Align the first generated level to the full reduction grid. Only
        // the real odd image edge can require a repeated last input pixel.
        let extent = u64::from(n.div_ceil(2));
        let begin = first.checked_mul(factor / 2)?;
        let stop = last.checked_mul(factor / 2)?.min(extent);
        Some((first as u32, end as u32, begin as u32, stop.checked_sub(begin)? as u32))
    };
    let (x, w, left, width) = axis(src.width, bounds.x0, bounds.x1)?;
    let (y, h, top, height) = axis(src.height, bounds.y0, bounds.y1)?;
    let full = u64::from(src.width.div_ceil(2)) * u64::from(src.height.div_ceil(2));
    if u64::from(width) * u64::from(height) > full / 4 {
        return None;
    }
    let window = Window { size: (w, h), origin: vec2(f64::from(x), f64::from(y)) };
    Some(Reduction { window, first: [left, top, width, height], depth })
}
