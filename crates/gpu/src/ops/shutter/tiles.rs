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
    let dense = (tiles as usize).checked_mul(plans.len())?;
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
    log::trace!(
        target: "effectcraft_gpu",
        "shutter tiles {} of {} groups at {origin:?} over {} active samples",
        lists.iter().flatten().map(|xy| xy.len() / 2).sum::<usize>(),
        (size.0.div_ceil(SIDE) * size.1.div_ceil(SIDE)) as usize * plans.len(),
        plans.len()
    );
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

#[cfg(test)]
mod tests {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_project::MatteKind;
    use effectcraft_raster::{Image, Sampling};
    use effectcraft_render::Placement;

    use super::super::{cropped_sum, plan, plan_warps};
    use super::*;
    use crate::ops;

    fn sweep() -> Placement {
        let mut matrices = Vec::new();
        for i in 0..40 {
            let step = f64::from(i);
            let at = Mat3::translate(vec2(17.25 + 12.1 * step, 17.75 + 6.4 * step));
            matrices.push(if i == 12 { at * Mat3::scale(vec2(0.125, 0.125)) } else { at });
        }
        matrices.push(Mat3::translate(vec2(-80.0, 90.0)));
        matrices.push(Mat3::translate(vec2(19.5, 21.25)));
        Placement { matrices, sampling: Sampling::Bicubic, seed: 39 }
    }

    #[test]
    fn tile_history_matches_every_intersecting_pose_and_finishes_in_target_zero() {
        let pl = sweep();
        let size = (513, 273);
        assert!(plan(size, (31, 19), &pl, 1.0).is_none());
        let crop = plan_warps(size, (31, 19), &pl, 1.0, true).unwrap();
        assert!(crop.plans.len() < pl.matrices.len());
        assert!(crop.plans.iter().any(|p| p.depth > 0));
        let lists = routes(&crop.plans, crop.origin, crop.size).unwrap();
        let cols = crop.size.0.div_ceil(SIDE);
        let rows = crop.size.1.div_ceil(SIDE);
        let mut history = vec![Vec::new(); (cols * rows) as usize];
        for (i, pair) in lists.iter().enumerate() {
            for (target, list) in pair.iter().enumerate() {
                for xy in list.chunks_exact(2) {
                    let tile = (xy[1] as u32 / SIDE) * cols + xy[0] as u32 / SIDE;
                    history[tile as usize].push((i, target));
                }
            }
        }
        assert!(history.iter().any(Vec::is_empty));
        assert!(history.iter().any(|v| v.len() > 2));
        for (tile, visits) in history.iter().enumerate() {
            let x = crop.origin[0] + tile as u32 % cols * SIDE;
            let y = crop.origin[1] + tile as u32 / cols * SIDE;
            let expected = crop.plans.iter().enumerate().filter_map(|(i, p)| {
                let [l, t, r, b] = p.params.f[4].map(|v| v as u32);
                (x < r && x + SIDE > l && y < b && y + SIDE > t).then_some(i)
            });
            assert!(visits.iter().map(|v| v.0).eq(expected));
            for (j, &(_, target)) in visits.iter().rev().enumerate() {
                assert_eq!(target, j % 2);
            }
        }
        assert!(routes(&crop.plans, crop.origin, (4096, 4096)).is_none());
        assert!(routes(&crop.plans[..2], crop.origin, crop.size).is_none());
        let still = Placement { matrices: vec![Mat3::IDENTITY; 64], ..pl };
        let dense = plan((1024, 1024), (319, 220), &still, 1.0).unwrap();
        assert!(routes(&dense.plans, dense.origin, dense.size).is_none());
    }

    #[test]
    fn tiled_sweep_matches_dense_shutter_through_inverted_matte_and_screen() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut e = Enc::new(g);
        let mut img = Image::new(31, 19);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = (i % 17) as f32 / 16.0;
            *p = [a * 0.7, a * 0.2, a * 0.9, a];
        }
        let src = g.upload_image(&img).unwrap();
        let pl = sweep();
        for (w, h) in [(513, 273), (753, 453)] {
            let dst = g.upload_image(&Image::filled(w, h, [0.2, 0.3, 0.1, 0.47])).unwrap();
            let clear = e.zeros(w, h);
            let sum = ops::accumulate_warps(&mut e, clear.clone(), &src, &pl.matrices, pl.sampling);
            let dense = ops::blend_full(&mut e, &clear, &sum, BlendMode::Normal, 0.81, pl.seed, None);
            let tiled = cropped_sum(&mut e, &clear, &src, &pl);
            if !g.has_kernel("warp_tiles") && w == 513 {
                assert!(tiled.is_none());
                continue;
            }
            let window = tiled.unwrap();
            let tiled = ops::blend_at(&mut e, &clear, (&window.img, window.origin), BlendMode::Normal, 0.81, pl.seed, None);
            let finish = |e: &mut Enc, body: &GpuImage| {
                let iso = ops::matte(e, body, &dst, MatteKind::LumaInverted);
                ops::blend_full(e, &dst, &iso, BlendMode::Screen, 0.79, pl.seed, Some(32768.0))
            };
            for (a, b) in [(dense.clone(), tiled.clone()), (finish(&mut e, &dense), finish(&mut e, &tiled))] {
                let want = e.download(&a).unwrap();
                let got = e.download(&b).unwrap();
                assert!(want.data.iter().any(|p| p[3] > 0.0));
                assert_eq!(want.data.len(), got.data.len());
                for (i, (x, y)) in want.data.iter().zip(&got.data).enumerate() {
                    assert_eq!(x.map(f32::to_bits), y.map(f32::to_bits), "width {w}, pixel {i}");
                }
            }
        }
    }
}
