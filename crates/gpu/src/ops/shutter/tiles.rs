//! Sparse shutter sums. Outside a weighted warp's clipped bounds the
//! kernel just copies the previous sum, so an untouched tile can stay put.

use super::{Enc, GpuImage, WarpPlan};
use crate::context::KernelImages;

const SIDE: u32 = 16;
pub(super) const MIN_SAMPLES: usize = 8;

// A UHD canvas fits in 32,400 groups. Cap each private RGBA32F image
// at 128 MiB, each dispatch below 65,535 groups and origin data at 2 MiB.
const MAX_TILES: u32 = 32_768;
const MAX_VISITS: usize = 262_144;

fn routes(plans: &[WarpPlan], origin: [u32; 2], (w, h): (u32, u32)) -> Option<Vec<[Vec<f32>; 2]>> {
    if plans.len() < MIN_SAMPLES {
        return None;
    }
    let cols = w.div_ceil(SIDE);
    let tiles = cols.checked_mul(h.div_ceil(SIDE))?;
    let dense = tiles as usize * plans.len();
    // Pay for two clears, origin uploads and up to two dispatches per
    // sample only when there is substantial work to remove.
    if tiles > MAX_TILES || dense < 16_384 {
        return None;
    }
    let mut rects = Vec::with_capacity(plans.len());
    let mut visits = 0;
    for plan in plans {
        let [x0, y0, x1, y1] = plan.params.f[4].map(|v| v as u32);
        let x = x0.checked_sub(origin[0])?..x1.checked_sub(origin[0])?;
        let y = y0.checked_sub(origin[1])?..y1.checked_sub(origin[1])?;
        if x.is_empty() || y.is_empty() || x.end > w || y.end > h {
            return None;
        }
        let cols = x.start / SIDE..x.end.div_ceil(SIDE);
        let rows = y.start / SIDE..y.end.div_ceil(SIDE);
        visits += cols.len() * rows.len();
        if visits > MAX_VISITS || visits * 4 > dense {
            return None;
        }
        rects.push((cols, rows));
    }

    // Assign in reverse, submit forward. Every tile's last visit writes
    // target zero. Earlier visits alternate regardless of how many poses
    // miss the tile. Both images start clear, including never-visited gaps.
    let mut next = vec![false; tiles as usize];
    let mut lists = vec![<[Vec<f32>; 2]>::default(); plans.len()];
    for ((xs, ys), pair) in rects.into_iter().zip(&mut lists).rev() {
        for y in ys {
            for x in xs.clone() {
                let target = &mut next[(y * cols + x) as usize];
                pair[usize::from(*target)].extend([(x * SIDE) as f32, (y * SIDE) as f32]);
                *target = !*target;
            }
        }
    }
    Some(lists)
}

pub(super) fn draw(e: &mut Enc, src: &GpuImage, plans: &mut [WarpPlan], origin: [u32; 2], size: (u32, u32)) -> Option<GpuImage> {
    let lists = routes(plans, origin, size)?;
    if !e.g.has_kernel("warp_tiles") {
        return None;
    }
    let targets = [e.image(size.0, size.1), e.image(size.0, size.1)];
    let mut reduced = Vec::new();
    for (plan, pair) in plans.iter_mut().zip(lists) {
        plan.params.u[1][..2].copy_from_slice(&origin);
        let img = plan.prefilter(e, src, &mut reduced);
        // Each invocation reads the opposite texture at its own output
        // coordinate. The two lists for this sample are disjoint.
        for (dst, xy) in pair.into_iter().enumerate() {
            if xy.is_empty() {
                continue;
            }
            let images = KernelImages { src: img, aux: Some(&targets[1 - dst]), out: &targets[dst] };
            let data = e.data(&xy);
            e.dispatch("warp_tiles", &plan.params, images, Some(&data), ((xy.len() / 2) as u32, 1));
        }
    }
    let [sum, _] = targets;
    Some(sum)
}
