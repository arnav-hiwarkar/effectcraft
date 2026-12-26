//! Keep each weighted warp local to the union of the samples' support.
//! Stencil misses and backdrops requiring quantization still receive
//! a full blend. A private rounded backdrop can receive just the patch.

use effectcraft_render::{MAX_ADAPTIVE_SAMPLES, Placement};

use super::{BlendMode, Enc, GpuImage, MatteKind, WarpOptions, WarpPlan, Window, accumulate_warps, blend_at, blend_full, matte, warp_plan};

mod tiles;

struct Shutter {
    origin: [u32; 2],
    size: (u32, u32),
    plans: Vec<WarpPlan>,
}

fn plan(dst: (u32, u32), src: (u32, u32), placement: &Placement, opacity: f32) -> Option<Shutter> {
    plan_warps(dst, src, placement, opacity, false)
}

fn plan_warps(dst: (u32, u32), src: (u32, u32), placement: &Placement, opacity: f32, allow_sweep: bool) -> Option<Shutter> {
    let count = placement.matrices.len();
    // Adaptive travel can exceed the base samples-per-frame limit of 64.
    // Below 2^23 every half-integer pixel centre is exact in f32.
    if !(1..=MAX_ADAPTIVE_SAMPLES as usize).contains(&count) || !opacity.is_finite() || dst.0.max(dst.1) > (1 << 23) {
        return None;
    }
    let weight = (count > 1).then_some(1.0 / count as f32);
    // A lone sample uses the normal warp directly. Shutter opacity belongs
    // to the Normal blend after summation, even if only one sample lands.
    let (opacity, seed) = if count == 1 { (opacity, placement.seed) } else { (1.0, 0) };
    let (mut left, mut top, mut right, mut bottom) = (dst.0, dst.1, 0u32, 0u32);
    let mut plans = Vec::new();
    for matrix in &placement.matrices {
        if !matrix.0.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let opts = WarpOptions { sampling: placement.sampling, mode: BlendMode::Normal, opacity, seed };
        // Same skip as accumulate_warps. An offscreen or singular sample
        // contributes zero but keeps its share of the shutter duration.
        let Some(plan) = warp_plan(dst, src, matrix, opts, weight, None) else { continue };
        if !plan.params.f[..3].iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        // Use the kernel's own clipped bounds, including its filter halo.
        // Round out to workgroups to keep the pool's set of sizes small.
        let [x0, y0, x1, y1] = plan.params.f[4].map(|v| v as u32);
        if x0 >= x1 || y0 >= y1 || x1 > dst.0 || y1 > dst.1 {
            return None;
        }
        left = left.min(x0 / 16 * 16);
        top = top.min(y0 / 16 * 16);
        right = right.max(x1.next_multiple_of(16).min(dst.0));
        bottom = bottom.max(y1.next_multiple_of(16).min(dst.1));
        let area = u64::from(right - left) * u64::from(bottom - top);
        let full = u64::from(dst.0) * u64::from(dst.1);
        // A wide union may still be sparse. Never admit a dense individual
        // sample or expand the isolation planner's half-frame budget.
        if area * 2 >= full && (!allow_sweep || count < tiles::MIN_SAMPLES || u64::from(x1 - x0) * u64::from(y1 - y0) * 2 >= full) {
            return None;
        }
        if plans.is_empty() {
            plans.try_reserve_exact(count).ok()?;
        }
        plans.push(plan);
    }
    if plans.is_empty() {
        return None;
    }
    Some(Shutter { origin: [left, top], size: (right - left, bottom - top), plans })
}

/// Keep the sum local for private canvases, including tiled wide sweeps.
pub(crate) fn shutter_sum(e: &mut Enc, dst: &GpuImage, src: &GpuImage, placement: &Placement) -> Window {
    cropped_sum(e, dst, src, placement).unwrap_or_else(|| {
        let clear = e.zeros(dst.width, dst.height);
        Window::full(accumulate_warps(e, clear, src, &placement.matrices, placement.sampling))
    })
}

fn cropped_sum(e: &mut Enc, dst: &GpuImage, src: &GpuImage, placement: &Placement) -> Option<Window> {
    // Finish admission before touching a texture or recording any commands.
    if placement.matrices.len() < 2 {
        return None;
    }
    let Shutter { origin, size: (w, h), mut plans } = plan_warps((dst.width, dst.height), (src.width, src.height), placement, 1.0, true)?;
    let acc = if let Some(sum) = tiles::draw(e, src, &mut plans, origin, (w, h)) {
        sum
    } else {
        // If the tile route declines a wide sweep, retain the ordinary
        // full-canvas path. Allocate a rectangular clear only on demand.
        if u64::from(w) * u64::from(h) * 2 >= u64::from(dst.width) * u64::from(dst.height) {
            return None;
        }
        log::trace!(
            target: "effectcraft_gpu",
            "shutter accumulator {w}x{h} at {origin:?} on {}x{}, {} active of {} samples",
            dst.width, dst.height, plans.len(), placement.matrices.len()
        );
        let clear = e.image(w, h);
        rectangular_warps(e, src, plans, origin, clear)
    };
    Some(Window { img: acc, origin })
}

fn local_warps(e: &mut Enc, src: &GpuImage, mut plans: Vec<WarpPlan>, origin: [u32; 2], acc: GpuImage) -> GpuImage {
    // The incoming transparent image may still be needed by the other
    // half of a matte pair. The tiled path owns both of its destinations.
    if let Some(sum) = tiles::draw(e, src, &mut plans, origin, (acc.width, acc.height)) {
        return sum;
    }
    rectangular_warps(e, src, plans, origin, acc)
}

fn rectangular_warps(e: &mut Enc, src: &GpuImage, plans: Vec<WarpPlan>, origin: [u32; 2], mut acc: GpuImage) -> GpuImage {
    let mut reduced = Vec::new();
    for mut plan in plans {
        // Adjust only the invocation coordinate. Translating the inverse
        // matrix instead would change rounding at fractional source edges.
        plan.params.u[1][..2].copy_from_slice(&origin);
        let img = plan.prefilter(e, src, &mut reduced);
        let next = e.scratch(acc.width, acc.height);
        e.pixels("warp_blend", &plan.params, img, Some(&acc), &next, None);
        acc = next;
    }
    acc
}

/// Keep a footprint at its own origin when a second source is dense,
/// far away or does not exist (adjustments and Preserve Transparency).
pub(crate) fn isolate(e: &mut Enc, size: (u32, u32), src: &GpuImage, at: &Placement, opacity: f32) -> Option<Window> {
    let crop = plan(size, (src.width, src.height), at, opacity)?;
    let Shutter { origin, size: (w, h), .. } = crop;
    let clear = e.image(w, h);
    let img = Isolation { src, at, opacity, crop }.draw(e, &clear, origin, false);
    Some(Window { img, origin })
}

/// A placement into transparent black, planned before any dispatch.
pub(crate) struct Isolation<'a> {
    src: &'a GpuImage,
    at: &'a Placement,
    opacity: f32,
    crop: Shutter,
}

impl<'a> Isolation<'a> {
    pub(crate) fn new(dst: &GpuImage, src: &'a GpuImage, at: &'a Placement, opacity: f32) -> Option<Self> {
        let crop = plan((dst.width, dst.height), (src.width, src.height), at, opacity)?;
        Some(Self { src, at, opacity, crop })
    }

    fn draw(self, e: &mut Enc, clear: &GpuImage, origin: [u32; 2], split: bool) -> GpuImage {
        if self.at.matrices.len() == 1 {
            return local_warps(e, self.src, self.crop.plans, origin, clear.clone());
        }
        // Each weighted sum already needs a Normal blend to apply opacity
        // and handle zero alpha. Use it to place the smaller sum inside
        // the matte window, without widening every sample or adding a pass.
        let (w, h) = self.crop.size;
        if split && (w, h) != (clear.width, clear.height) {
            let own = self.crop.origin;
            let offset = [own[0] - origin[0], own[1] - origin[1]];
            let empty = e.image(w, h);
            let local = local_warps(e, self.src, self.crop.plans, own, empty);
            return blend_at(e, clear, (&local, offset), BlendMode::Normal, self.opacity, self.at.seed, None);
        }
        let local = local_warps(e, self.src, self.crop.plans, origin, clear.clone());
        blend_full(e, clear, &local, BlendMode::Normal, self.opacity, self.at.seed, None)
    }

    pub(crate) fn matted(self, e: &mut Enc, dst: &GpuImage, mask: Isolation<'_>, kind: MatteKind) -> Option<Window> {
        let size = (dst.width, dst.height);
        let shared = shared_window(size, &self.crop, &mask.crop);
        let (origin, (w, h)) = shared.or_else(|| bounded_union(size, &self.crop, &mask.crop))?;
        let split = shared.is_none();
        log::trace!(
            target: "effectcraft_gpu",
            "isolated matte {w}x{h} at {origin:?} on {}x{}, {}+{} active samples, split={split}",
            dst.width, dst.height, self.crop.plans.len(), mask.crop.plans.len()
        );
        let clear = e.image(w, h);
        let body = self.draw(e, &clear, origin, split);
        let mask = mask.draw(e, &clear, origin, split);
        let iso = matte(e, &body, &mask, kind);
        Some(Window { img: iso, origin })
    }
}

// Inverted mattes also keep the uncovered body. Outside the union the two
// isolated images are both transparent black, for every matte kind.
fn bounded_union(dst: (u32, u32), a: &Shutter, b: &Shutter) -> Option<([u32; 2], (u32, u32))> {
    let x = a.origin[0].min(b.origin[0]);
    let y = a.origin[1].min(b.origin[1]);
    let w = (a.origin[0] + a.size.0).max(b.origin[0] + b.size.0) - x;
    let h = (a.origin[1] + a.size.1).max(b.origin[1] + b.size.1) - y;
    (u64::from(w) * u64::from(h) * 2 < u64::from(dst.0) * u64::from(dst.1)).then_some(([x, y], (w, h)))
}

// A shared accumulator size saves a clear when the extra warp work is cheap.
// Otherwise only the post-sum blends and the matte need the bounded union.
fn shared_window(dst: (u32, u32), a: &Shutter, b: &Shutter) -> Option<([u32; 2], (u32, u32))> {
    let window @ (_, (w, h)) = bounded_union(dst, a, b)?;
    let area = u64::from(w) * u64::from(h);
    let full = u64::from(dst.0) * u64::from(dst.1);
    // Each weighted warp already has a private crop. Charge every extra
    // pixel on every active sample against the same half-canvas budget.
    // Charging a single-sample placement too is conservative.
    let extra = |p: &Shutter| {
        let own = u64::from(p.size.0) * u64::from(p.size.1);
        (area - own) * p.plans.len() as u64
    };
    ((area + extra(a) + extra(b)) * 2 < full).then_some(window)
}

#[cfg(test)]
mod tests {
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::{Image, Sampling};

    use super::*;
    use crate::{ops, walk};

    fn path(sampling: Sampling) -> Placement {
        Placement {
            sampling,
            seed: 1729,
            matrices: vec![
                Mat3::translate(vec2(-120.0, -30.0)),
                Mat3::translate(vec2(187.25, 89.125)),
                Mat3::translate(vec2(205.375, 91.25)) * Mat3::scale(vec2(0.125, 0.125)),
                Mat3::scale(vec2(0.0, 1.0)),
                Mat3::translate(vec2(222.25, 98.875)) * Mat3::rotate_deg(21.0),
                Mat3::translate(vec2(245.75, 129.5)),
            ],
        }
    }

    #[test]
    fn shutter_support_preserves_missing_sample_weights_and_declines_wide_sweeps() {
        let mut pl = path(Sampling::Bilinear);
        let crop = plan((259, 133), (31, 19), &pl, 1.0).unwrap();
        assert!(crop.plans.len() < pl.matrices.len());
        assert!(crop.plans.iter().any(|p| p.depth > 0));
        for warp in &crop.plans {
            assert_eq!(warp.params.f[3][1], 1.0 / pl.matrices.len() as f32);
        }
        assert!(crop.origin[0] > 0 && crop.origin[1] > 0);
        assert_eq!((crop.origin[0] + crop.size.0, crop.origin[1] + crop.size.1), (259, 133));
        pl.matrices.push(Mat3::IDENTITY);
        assert!(plan((259, 133), (31, 19), &pl, 1.0).is_none());
        pl.matrices = vec![Mat3::translate(vec2(-100.0, 0.0)); 3];
        assert!(plan((259, 133), (31, 19), &pl, 1.0).is_none());
        pl.matrices.push(Mat3::translate(vec2(f64::NAN, 0.0)));
        assert!(plan((259, 133), (31, 19), &pl, 1.0).is_none());
    }

    #[test]
    fn adaptive_shutter_preserves_the_duration_of_clipped_samples() {
        let count = effectcraft_render::adaptive_samples(1000.0, 16, u32::MAX);
        let mut pl = Placement {
            matrices: (0..count).map(|i| Mat3::translate(vec2(i as f64 - 80.25, 50.5))).collect(),
            sampling: Sampling::Bilinear,
            seed: 1,
        };
        let crop = plan((513, 259), (19, 13), &pl, 1.0).unwrap();
        assert!(crop.plans.len() > 64 && crop.plans.len() < count);
        assert!(crop.plans.iter().all(|p| p.params.f[3][1] == 1.0 / count as f32));
        pl.matrices.push(Mat3::IDENTITY);
        assert!(plan((513, 259), (19, 13), &pl, 1.0).is_none());
    }

    #[test]
    fn shared_support_declines_distant_inputs_and_expensive_shutter_expansion() {
        let dst = (1024, 512);
        let make = |x, y, count| {
            let pl = Placement { matrices: vec![Mat3::translate(vec2(x, y)); count], sampling: Sampling::Nearest, seed: 0 };
            plan(dst, (31, 19), &pl, 1.0).unwrap()
        };
        let left = make(5.0, 5.0, 1);
        let right = make(980.0, 470.0, 1);
        assert!(shared_window(dst, &left, &right).is_none());
        assert!(bounded_union(dst, &left, &right).is_none());
        let near = make(200.0, 5.0, 1);
        assert!(shared_window(dst, &left, &near).is_some());
        let repeated = make(5.0, 5.0, 64);
        assert!(shared_window(dst, &repeated, &near).is_none());
        assert!(bounded_union(dst, &repeated, &near).is_some());
        assert!(shared_window(dst, &repeated, &left).is_some());
    }

    #[test]
    fn local_matte_matches_full_isolation_including_uncovered_and_inverted_pixels() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut e = Enc::new(g);
        let dst = g.upload_image(&Image::filled(259, 133, [0.123, 0.212, 0.314, 0.617])).unwrap();
        let clear = e.zeros(dst.width, dst.height);
        let src = g.upload_image(&Image::filled(31, 19, [0.46, 0.22, 0.18, 0.8])).unwrap();
        let mut img = Image::new(17, 13);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = (i % 11) as f32 / 10.0;
            *p = [a, a * 0.4, a * 0.1, a];
        }
        let mask = g.upload_image(&img).unwrap();
        let still = Placement { matrices: vec![Mat3::translate(vec2(192.75, 92.5))], sampling: Sampling::Nearest, seed: 97 };
        let motion = path(Sampling::Bicubic);
        let mut partial = path(Sampling::Bilinear);
        partial.matrices.truncate(2); // one miss, one hit
        // This compact shutter starts below and to the right of the broad
        // one. Expanding every sample to the union exceeds the shared budget.
        let tight = Placement {
            matrices: (0..12).map(|i| Mat3::translate(vec2(229.25 + f64::from(i) * 0.25, 108.75))).collect(),
            sampling: Sampling::Bilinear,
            seed: 53,
        };
        let size = (dst.width, dst.height);
        let a = plan(size, (src.width, src.height), &tight, 1.0).unwrap();
        let b = plan(size, (mask.width, mask.height), &motion, 0.71).unwrap();
        assert!(shared_window(size, &a, &b).is_none());
        assert!(bounded_union(size, &a, &b).is_some());
        for (at, pos, mode, levels) in [
            (&still, &still, BlendMode::Screen, None),
            (&motion, &still, BlendMode::StencilLuma, Some(255.0)),
            (&still, &partial, BlendMode::Dissolve, Some(32768.0)),
            (&motion, &partial, BlendMode::Screen, None),
            (&tight, &motion, BlendMode::Screen, Some(255.0)),
            (&motion, &tight, BlendMode::Dissolve, Some(32768.0)),
        ] {
            let body = walk::place_uploaded(&mut e, &clear, &src, at, BlendMode::Normal, 1.0, None);
            let track = walk::place_uploaded(&mut e, &clear, &mask, pos, BlendMode::Normal, 0.71, None);
            for kind in MatteKind::ALL {
                let iso = ops::matte(&mut e, &body, &track, kind);
                let dense = ops::blend_full(&mut e, &dst, &iso, mode, 0.83, at.seed, levels);
                let a = Isolation::new(&dst, &src, at, 1.0).unwrap();
                let b = Isolation::new(&dst, &mask, pos, 0.71).unwrap();
                let window = a.matted(&mut e, &dst, b, kind).unwrap();
                let mut local = dst.clone();
                ops::blend_window(&mut e, &mut local, &window, mode, 0.83, at.seed, levels);
                let want = e.download(&dense).unwrap();
                let got = e.download(&local).unwrap();
                assert_eq!(want.data.len(), got.data.len());
                for (i, (p, q)) in want.data.iter().zip(&got.data).enumerate() {
                    assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}, {mode:?}, {kind:?}");
                }
            }
        }
    }

    #[test]
    fn one_warp_keeps_its_opacity_and_refuses_an_unbounded_crop() {
        let mut pl = path(Sampling::Bicubic);
        pl.matrices = vec![Mat3::translate(vec2(157.25, 73.75))];
        let crop = plan((259, 133), (31, 19), &pl, 0.625).unwrap();
        assert!(crop.origin[0] > 0 && crop.origin[1] > 0);
        assert_eq!(crop.plans[0].params.f[3][0], 0.625);
        assert!(plan((259, 133), (31, 19), &pl, f32::NAN).is_none());
        assert!(plan((1 << 24, 133), (31, 19), &pl, 1.0).is_none());
        pl.matrices = vec![Mat3::IDENTITY];
        assert!(plan((259, 133), (259, 133), &pl, 1.0).is_none());
    }

    #[test]
    fn independent_matte_and_shutter_windows_match_dense_placement() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut input = Image::new(31, 19);
        for (i, p) in input.data.iter_mut().enumerate() {
            let a = (i % 7) as f32 / 6.0;
            *p = [1.25 * a, 0.5 * a, -0.2 * a, a];
        }
        let src = g.upload_image(&input).unwrap();
        let dst = g.upload_image(&Image::filled(259, 133, [0.31, 0.17, 0.25, 0.65])).unwrap();
        let mut e = Enc::new(g);
        let size = (dst.width, dst.height);
        let clear = e.zeros(size.0, size.1);
        let layer = path(Sampling::Bicubic);
        let acc = ops::accumulate_warps(&mut e, clear.clone(), &src, &layer.matrices, layer.sampling);
        let dense = Window::full(blend_full(&mut e, &clear, &acc, BlendMode::Normal, 1.0, layer.seed, None));
        let crop = isolate(&mut e, size, &src, &layer, 1.0).unwrap();
        let mut mask = path(Sampling::Bilinear);
        mask.matrices = vec![Mat3::translate(vec2(172.75, 77.25))];
        let full_mask = Window::full(walk::place_uploaded(&mut e, &clear, &src, &mask, BlendMode::Normal, 0.67, None));
        let mask = isolate(&mut e, size, &src, &mask, 0.67).unwrap();
        assert_ne!(mask.origin, crop.origin);
        for kind in [MatteKind::Alpha, MatteKind::AlphaInverted, MatteKind::Luma, MatteKind::LumaInverted] {
            let want = ops::matte_windows(&mut e, &dense, &full_mask, kind);
            let got = ops::matte_windows(&mut e, &crop, &mask, kind);
            assert!(got.img.width < dst.width && got.img.height < dst.height);
            for mode in [BlendMode::Screen, BlendMode::Dissolve, BlendMode::StencilAlpha] {
                let read = |e: &mut Enc, input: &Window| {
                    let out = ops::blend_at(e, &dst, (&input.img, input.origin), mode, 0.81, layer.seed, Some(255.0));
                    e.download(&out).unwrap()
                };
                let expected = read(&mut e, &want);
                let actual = read(&mut e, &got);
                for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
                    assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "pixel {i} {mode:?} {kind:?}");
                }
            }
            let a = ops::preserve(&mut e, &got, &dst);
            let b = ops::preserve(&mut e, &want, &dst);
            let a = e.download(&a).unwrap();
            let b = e.download(&b).unwrap();
            assert!(a.data.iter().zip(&b.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
        }
    }

    #[test]
    fn private_shutter_finish_retains_global_noise_and_dense_stencil_misses() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut e = Enc::new(g);
        let src = g.upload_image(&crate::tests::pattern(53, 31, 19)).unwrap();
        let backdrop = g.upload_image(&crate::tests::pattern(19, 259, 133)).unwrap();
        let pl = path(Sampling::Bilinear);
        let clear = e.zeros(backdrop.width, backdrop.height);
        let dense = ops::accumulate_warps(&mut e, clear, &src, &pl.matrices, pl.sampling);
        let sum = shutter_sum(&mut e, &backdrop, &src, &pl);
        assert!(sum.origin[0] > 0 && sum.origin[1] > 0);
        for (mode, levels) in [
            (BlendMode::Screen, None),
            (BlendMode::Normal, Some(255.0)),
            (BlendMode::Dissolve, Some(32768.0)),
            (BlendMode::StencilAlpha, Some(255.0)),
            (BlendMode::SilhouetteLuma, None),
        ] {
            let mut canvas = match levels {
                Some(l) => ops::quantize(&mut e, &backdrop, l),
                None => e.crop(&backdrop, 0, 0, backdrop.width, backdrop.height),
            };
            let old = canvas.texture.clone();
            let reference = blend_full(&mut e, &canvas, &dense, mode, 0.81, pl.seed, levels);
            ops::blend_window(&mut e, &mut canvas, &sum, mode, 0.81, pl.seed, levels);
            assert_eq!(canvas.texture != old, mode.is_stencil(), "{mode:?}");
            assert_eq!(canvas.levels, levels);
            let want = e.download(&reference).unwrap();
            let got = e.download(&canvas).unwrap();
            assert_eq!(want.data.len(), got.data.len());
            for (i, (a, b)) in want.data.iter().zip(&got.data).enumerate() {
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "pixel {i}, {mode:?}");
            }
        }
    }

    #[test]
    fn cropped_shutter_matches_every_full_canvas_bit_including_stencil_and_matte() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut img = Image::new(31, 19);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = (i % 13) as f32 / 12.0;
            *p = [a * 0.75, a * (i % 17) as f32 / 16.0, a * 0.3, a];
        }
        let src = g.upload_image(&img).unwrap();
        let dst = g.upload_image(&Image::filled(259, 133, [0.123, 0.212, 0.314, 0.617])).unwrap();
        let mut e = Enc::new(g);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let pl = path(sampling);
            let clear = e.zeros(dst.width, dst.height);
            let dense = ops::accumulate_warps(&mut e, clear.clone(), &src, &pl.matrices, sampling);
            for (mode, levels) in [
                (BlendMode::Normal, None),
                (BlendMode::StencilAlpha, Some(255.0)),
                (BlendMode::Dissolve, Some(32768.0)),
                (BlendMode::Screen, None),
            ] {
                let target = if mode == BlendMode::Normal { &clear } else { &dst };
                let want = ops::blend_full(&mut e, target, &dense, mode, 0.83, pl.seed, levels);
                let got = walk::place_uploaded(&mut e, target, &src, &pl, mode, 0.83, levels);
                if mode == BlendMode::Normal {
                    let a = e.download(&got).unwrap();
                    let b = e.download(&want).unwrap();
                    assert!(a.data.iter().zip(&b.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
                }
                let read = |e: &mut Enc, image: &GpuImage| {
                    let output = if mode == BlendMode::Normal {
                        let iso = ops::matte(e, image, &dst, MatteKind::LumaInverted);
                        let kept = ops::preserve(e, &Window::full(iso), &dst);
                        ops::blend_full(e, &dst, &kept, BlendMode::Screen, 0.65, pl.seed, Some(255.0))
                    } else {
                        image.clone()
                    };
                    e.download(&output).unwrap()
                };
                let expected = read(&mut e, &want);
                let actual = read(&mut e, &got);
                for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
                    assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "pixel {i}, mode {mode:?}, filter {sampling:?}");
                }
            }
        }
    }
}
