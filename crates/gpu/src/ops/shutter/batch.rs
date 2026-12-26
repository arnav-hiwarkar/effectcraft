//! A shutter whose samples overlap heavily can keep its running sum in
//! registers. Every sample still uses the original warp grid and weight.

use super::{Enc, GpuImage, WarpPlan};
use crate::context::Params;

const ENTRY: &str = "shutter_sum";
pub(super) const MAX_POSES: usize = 32;

/// Only accept a common prefilter level, sampler and original shutter
/// weight. Plans missing the frame were already removed by plan_warps.
fn parameters(plans: &[WarpPlan], origin: [u32; 2], (w, h): (u32, u32)) -> Option<Params> {
    if !(4..=MAX_POSES).contains(&plans.len()) {
        return None;
    }
    let area = u64::from(w) * u64::from(h);
    let first = &plans[0];
    let sampling = first.params.u[0][1];
    let weight = first.params.f[3][1];
    // Bound the work of a single dispatch, particularly on large bicubic
    // images. Very small windows rarely amortize an extra storage upload.
    let taps = match sampling {
        0 => 1,
        1 => 4,
        2 => 16,
        _ => return None,
    };
    if area < 1024 || !weight.is_finite() || weight <= 0.0 {
        return None;
    }
    let mut visits = 0u64;
    for plan in plans {
        let p = &plan.params;
        if plan.depth != first.depth
            || p.u[0][1] != sampling
            || p.u[0][3] != 1
            || p.f[3][1] != weight
            || p.f[2][..3] != [0.0, 0.0, 1.0]
            || !p.f[..2].iter().flatten().all(|v| v.is_finite())
        {
            return None;
        }
        // A track may be evaluated on a smaller body's grid.
        let [x0, y0, x1, y1] = p.f[4].map(|v| v as u32);
        let dx = x1.min(origin[0] + w).saturating_sub(x0.max(origin[0]));
        let dy = y1.min(origin[1] + h).saturating_sub(y0.max(origin[1]));
        visits += u64::from(dx) * u64::from(dy);
    }
    if visits * 4 < area * plans.len() as u64 {
        return None;
    }
    // Reuse a fetch, never its addition. Compare the exact rows and
    // clipping bounds seen by the shader, including signed zeros.
    let mut held = 0u32;
    for (i, pair) in plans.windows(2).enumerate() {
        if [0usize, 1, 4].into_iter().all(|j| pair[0].params.f[j].map(f32::to_bits) == pair[1].params.f[j].map(f32::to_bits)) {
            held |= 1 << (i + 1);
        }
    }
    let reads = plans.len() as u64 - u64::from(held.count_ones());
    if area * reads * taps > 1 << 30 || area * plans.len() as u64 > 1 << 28 {
        return None;
    }
    let mut p = Params::default();
    p.u[0] = [origin[0], origin[1], plans.len() as u32, sampling];
    p.u[1][0] = held;
    p.f[0][0] = weight;
    Some(p)
}

/// The output always starts at transparent black. No opacity, blend, matte
/// or quantization belongs inside this sum, including for zero-alpha RGB.
pub(super) fn sum(e: &mut Enc, src: &GpuImage, plans: &[WarpPlan], origin: [u32; 2], size: (u32, u32)) -> Option<GpuImage> {
    let p = parameters(plans, origin, size)?;
    if !e.g.has_kernel(ENTRY) {
        return None;
    }
    let mut poses = Vec::with_capacity(plans.len() * 10);
    for plan in plans {
        poses.extend_from_slice(&plan.params.f[4]);
        poses.extend_from_slice(&plan.params.f[0][..3]);
        poses.extend_from_slice(&plan.params.f[1][..3]);
    }
    let data = e.data(&poses);
    let mut reduced = Vec::new();
    let img = plans[0].prefilter(e, src, &mut reduced);
    let out = e.scratch(size.0, size.1);
    e.pixels(ENTRY, &p, img, None, &out, Some(&data));
    log::trace!(target: "effectcraft_gpu", "ordered shutter sum {:?} at {origin:?}, {} active poses", size, plans.len());
    Some(out)
}

#[cfg(test)]
mod tests {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_project::MatteKind;
    use effectcraft_raster::{Image, Sampling};
    use effectcraft_render::Placement;

    use super::super::{Coverage, plan_warps};
    use super::*;
    use crate::{ops, walk};

    fn motion(x: f64, y: f64, sampling: Sampling) -> Placement {
        let at = |dx, dy| Mat3::translate(vec2(x + dx, y + dy));
        Placement {
            sampling,
            seed: 37,
            matrices: vec![
                at(-500.0, 0.0),
                at(0.125, 0.875),
                at(0.125, 0.875),
                at(1.0, 0.5) * Mat3::rotate_deg(2.0),
                Mat3::scale(vec2(0.0, 1.0)),
                at(2.5, -0.125),
                at(3.75, -1.0),
                at(0.125, 0.875),
            ],
        }
    }

    #[test]
    fn a_skipped_pose_keeps_its_weight_and_a_mixed_mip_or_sparse_sweep_declines() {
        let mut path = motion(18.0, 4.0, Sampling::Bilinear);
        let plan = |p: &Placement| plan_warps((257, 143), (93, 59), p, 1.0, Coverage::Full).unwrap();
        let local = plan(&path);
        assert!(local.plans.len() < path.matrices.len());
        let params = parameters(&local.plans, local.origin, local.size).unwrap();
        assert_eq!(params.f[0][0], 1.0 / path.matrices.len() as f32);
        // First two active poses match, the last is a nonadjacent revisit.
        assert_eq!(params.u[1][0], 1 << 1);
        path.matrices[2] = Mat3::translate(vec2(30.0, 15.0)) * Mat3::scale(vec2(0.125, 0.125));
        let mixed = plan(&path);
        assert!(mixed.plans.iter().any(|p| p.depth != 0));
        assert!(parameters(&mixed.plans, mixed.origin, mixed.size).is_none());
        path.matrices = (0..8).map(|i| Mat3::translate(vec2(f64::from(i * 30), 15.0))).collect();
        let sparse = plan_warps((257, 143), (15, 11), &path, 1.0, Coverage::Full).unwrap();
        assert!(parameters(&sparse.plans, sparse.origin, sparse.size).is_none());
    }

    #[test]
    fn held_bicubic_pose_can_reach_the_high_bit_without_exceeding_the_fetch_budget() {
        let mut path = motion(0.0, 0.0, Sampling::Bicubic);
        path.matrices = vec![Mat3::IDENTITY; MAX_POSES];
        let size = (3840, 2160);
        let dense = plan_warps(size, size, &path, 1.0, Coverage::Full).unwrap();
        let p = parameters(&dense.plans, dense.origin, dense.size).unwrap();
        assert_eq!(p.u[1][0], u32::MAX - 1);
        for (i, m) in path.matrices.iter_mut().enumerate() {
            *m = Mat3::translate(vec2(i as f64, 0.0));
        }
        let moving = plan_warps(size, size, &path, 1.0, Coverage::Full).unwrap();
        assert!(parameters(&moving.plans, moving.origin, moving.size).is_none());
    }

    #[test]
    fn ordered_sum_and_matted_screen_match_separate_warps_bitwise() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let available = g.has_kernel(ENTRY);
        let mut e = Enc::new(g);
        let mut photo = crate::tests::pattern(7, 93, 59);
        for p in photo.data.iter_mut().step_by(5) {
            *p = [1.25, 0.25, -0.125, 0.0];
        }
        let src = g.upload_image(&photo).unwrap();
        for (w, h, x, y) in [(127, 73, 18.0, 4.0), (257, 143, 171.0, 97.0)] {
            let canvas = g.upload_image(&crate::tests::pattern(3, w, h)).unwrap();
            let clear = e.zeros(w, h);
            for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
                let mut path = motion(x, y, sampling);
                // A non-power-of-two denominator makes replacing repeated
                // additions by a multiplied weight observable.
                path.matrices.push(path.matrices[1]);
                let plan = plan_warps((w, h), (photo.width, photo.height), &path, 1.0, Coverage::Full).unwrap();
                let raw = sum(&mut e, &src, &plan.plans, plan.origin, plan.size);
                assert_eq!(raw.is_some(), available);
                let dense = ops::accumulate_warps(&mut e, clear.clone(), &src, &path.matrices, sampling);
                if let Some(raw) = raw {
                    let reference = e.download(&dense).unwrap();
                    let want = reference.crop(i64::from(plan.origin[0]), i64::from(plan.origin[1]), plan.size.0, plan.size.1);
                    same_bits(&want, &e.download(&raw).unwrap());
                }

                let got = walk::place_uploaded(&mut e, &clear, &src, &path, BlendMode::Normal, 0.71, None);
                let expected = ops::blend_full(&mut e, &clear, &dense, BlendMode::Normal, 0.71, path.seed, None);
                let finish = |e: &mut Enc, img: &GpuImage| {
                    let masked = ops::matte(e, img, &canvas, MatteKind::LumaInverted);
                    let out = ops::blend_full(e, &canvas, &masked, BlendMode::Screen, 0.87, path.seed, Some(255.0));
                    e.download(&out).unwrap()
                };
                same_bits(&finish(&mut e, &expected), &finish(&mut e, &got));
            }
        }
    }

    fn same_bits(a: &Image, b: &Image) {
        assert_eq!((a.width, a.height), (b.width, b.height));
        for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}");
        }
    }
}
