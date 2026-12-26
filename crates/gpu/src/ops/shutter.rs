//! Keep each weighted warp local to the union of the samples' support.
//! The last blend still visits every pixel, including transparent stencil
//! misses and canvas pixels needing quantization.

use effectcraft_render::Placement;

use super::{BlendMode, Enc, GpuImage, MatteKind, WarpOptions, WarpPlan, blend_at, blend_full, matte, matte_at, warp_plan};

struct Shutter {
    origin: [u32; 2],
    size: (u32, u32),
    plans: Vec<WarpPlan>,
}

/// Union of the kernel's clipped bounds including its filter halo. The
/// workgroup rounding also limits how many sizes enter the texture pool.
pub(crate) struct Support {
    dst: (u32, u32),
    bounds: [u32; 4],
}

impl Support {
    pub(crate) fn new(dst: (u32, u32)) -> Option<Self> {
        // Each half-integer pixel centre must be exactly representable.
        (dst.0.max(dst.1) <= 1 << 23).then_some(Self { dst, bounds: [dst.0, dst.1, 0, 0] })
    }

    pub(crate) fn include(&mut self, plan: &WarpPlan) -> Option<()> {
        if !plan.params.f[..3].iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let [x0, y0, x1, y1] = plan.params.f[4].map(|v| v as u32);
        if x0 >= x1 || y0 >= y1 || x1 > self.dst.0 || y1 > self.dst.1 {
            return None;
        }
        let [left, top, right, bottom] = self.bounds;
        self.bounds = [
            left.min(x0 / 16 * 16),
            top.min(y0 / 16 * 16),
            right.max(x1.next_multiple_of(16).min(self.dst.0)),
            bottom.max(y1.next_multiple_of(16).min(self.dst.1)),
        ];
        let [_, _, w, h] = self.window()?;
        let area = u64::from(w) * u64::from(h);
        (area * 2 < u64::from(self.dst.0) * u64::from(self.dst.1)).then_some(())
    }

    pub(crate) fn window(&self) -> Option<[u32; 4]> {
        let [x, y, right, bottom] = self.bounds;
        if right <= x || bottom <= y {
            return None;
        }
        Some([x, y, right - x, bottom - y])
    }
}

fn plan(dst: (u32, u32), src: (u32, u32), placement: &Placement, opacity: f32) -> Option<Shutter> {
    let count = placement.matrices.len();
    if !(1..=64).contains(&count) || !opacity.is_finite() {
        return None;
    }
    let weight = (count > 1).then_some(1.0 / count as f32);
    // A lone sample uses the normal warp directly. Shutter opacity belongs
    // to the Normal blend after summation, even if only one sample lands.
    let (opacity, seed) = if count == 1 { (opacity, placement.seed) } else { (1.0, 0) };
    let mut support = Support::new(dst)?;
    let mut plans = Vec::new();
    for matrix in &placement.matrices {
        if !matrix.0.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let opts = WarpOptions { sampling: placement.sampling, mode: BlendMode::Normal, opacity, seed };
        // Same skip as accumulate_warps. An offscreen or singular sample
        // contributes zero but keeps its share of the shutter duration.
        let Some(plan) = warp_plan(dst, src, matrix, opts, weight, None) else { continue };
        support.include(&plan)?;
        if plans.is_empty() {
            plans.try_reserve_exact(count).ok()?;
        }
        plans.push(plan);
    }
    let [left, top, w, h] = support.window()?;
    Some(Shutter { origin: [left, top], size: (w, h), plans })
}

pub(crate) fn blend(
    e: &mut Enc,
    dst: &GpuImage,
    src: &GpuImage,
    placement: &Placement,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> Option<GpuImage> {
    // Finish admission before touching a texture or recording any commands.
    if placement.matrices.len() < 2 {
        return None;
    }
    let Shutter { origin, size: (w, h), plans } = plan((dst.width, dst.height), (src.width, src.height), placement, 1.0)?;
    log::trace!(
        target: "effectcraft_gpu",
        "shutter accumulator {w}x{h} at {origin:?} on {}x{}, {} active of {} samples",
        dst.width, dst.height, plans.len(), placement.matrices.len()
    );
    let clear = e.image(w, h);
    let acc = local_warps(e, src, plans, origin, clear);
    Some(blend_at(e, dst, (&acc, origin), (mode, false), opacity, placement.seed, levels))
}

fn local_warps(e: &mut Enc, src: &GpuImage, plans: Vec<WarpPlan>, origin: [u32; 2], mut acc: GpuImage) -> GpuImage {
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

/// A placement into transparent black, planned before any dispatch.
pub(crate) struct Isolation<'a> {
    src: &'a GpuImage,
    at: &'a Placement,
    opacity: f32,
    crop: Shutter,
}

impl<'a> Isolation<'a> {
    pub(crate) fn new(size: (u32, u32), src: &'a GpuImage, at: &'a Placement, opacity: f32) -> Option<Self> {
        let crop = plan(size, (src.width, src.height), at, opacity)?;
        Some(Self { src, at, opacity, crop })
    }

    fn draw(self, e: &mut Enc, clear: &GpuImage, origin: [u32; 2]) -> GpuImage {
        let local = local_warps(e, self.src, self.crop.plans, origin, clear.clone());
        if self.at.matrices.len() == 1 {
            return local;
        }
        // Keep the original zero-alpha handling and opacity after the sum.
        blend_full(e, clear, &local, BlendMode::Normal, self.opacity, self.at.seed, None)
    }

    pub(crate) fn local(self, e: &mut Enc) -> (GpuImage, [u32; 2]) {
        let origin = self.crop.origin;
        let clear = e.image(self.crop.size.0, self.crop.size.1);
        (self.draw(e, &clear, origin), origin)
    }

    pub(crate) fn masked(self, e: &mut Enc, dst: &GpuImage, mask: Isolation<'_>, kind: MatteKind) -> (GpuImage, [u32; 2]) {
        let Some((origin, (w, h))) = shared_window((dst.width, dst.height), &self.crop, &mask.crop) else {
            // A distant partner must not expand every shutter sample.
            let (a, x) = self.local(e);
            let (b, y) = mask.local(e);
            return matte_at(e, (&a, x), (&b, y), kind);
        };
        log::trace!(
            target: "effectcraft_gpu",
            "isolated matte {w}x{h} at {origin:?} on {}x{}, {}+{} active samples",
            dst.width, dst.height, self.crop.plans.len(), mask.crop.plans.len()
        );
        let clear = e.image(w, h);
        let body = self.draw(e, &clear, origin);
        let mask = mask.draw(e, &clear, origin);
        (matte(e, &body, &mask, kind), origin)
    }
}

// Inverted mattes also keep the uncovered body. Outside the union the two
// isolated images are both transparent black, for every matte kind.
fn shared_window(dst: (u32, u32), a: &Shutter, b: &Shutter) -> Option<([u32; 2], (u32, u32))> {
    let x = a.origin[0].min(b.origin[0]);
    let y = a.origin[1].min(b.origin[1]);
    let w = (a.origin[0] + a.size.0).max(b.origin[0] + b.size.0) - x;
    let h = (a.origin[1] + a.size.1).max(b.origin[1] + b.size.1) - y;
    let area = u64::from(w) * u64::from(h);
    let full = u64::from(dst.0) * u64::from(dst.1);
    // Each weighted warp already has a private crop. Charge every extra
    // pixel on every active sample against the same half-canvas budget.
    // Charging a single-sample placement too is conservative.
    let extra = |p: &Shutter| {
        let own = u64::from(p.size.0) * u64::from(p.size.1);
        (area - own) * p.plans.len() as u64
    };
    ((area + extra(a) + extra(b)) * 2 < full).then_some(([x, y], (w, h)))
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
    fn shared_support_declines_distant_inputs_and_expensive_shutter_expansion() {
        let dst = (1024, 512);
        let make = |x, y, count| {
            let pl = Placement { matrices: vec![Mat3::translate(vec2(x, y)); count], sampling: Sampling::Nearest, seed: 0 };
            plan(dst, (31, 19), &pl, 1.0).unwrap()
        };
        let left = make(5.0, 5.0, 1);
        let right = make(980.0, 470.0, 1);
        assert!(shared_window(dst, &left, &right).is_none());
        let near = make(200.0, 5.0, 1);
        assert!(shared_window(dst, &left, &near).is_some());
        let repeated = make(5.0, 5.0, 64);
        assert!(shared_window(dst, &repeated, &near).is_none());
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
        let distant = Placement { matrices: vec![Mat3::translate(vec2(6.75, 3.125))], sampling: Sampling::Bilinear, seed: 102 };
        let mut partial = path(Sampling::Bilinear);
        partial.matrices.truncate(2); // one miss, one hit
        for (at, pos, mode, levels) in [
            (&still, &still, BlendMode::Screen, None),
            (&motion, &still, BlendMode::StencilLuma, Some(255.0)),
            (&still, &partial, BlendMode::Dissolve, Some(32768.0)),
            (&motion, &partial, BlendMode::Screen, None),
            (&motion, &distant, BlendMode::StencilAlpha, None),
            (&distant, &motion, BlendMode::Screen, Some(255.0)),
        ] {
            let body = walk::place_uploaded(&mut e, &clear, &src, at, BlendMode::Normal, 1.0, None);
            let track = walk::place_uploaded(&mut e, &clear, &mask, pos, BlendMode::Normal, 0.71, None);
            for kind in MatteKind::ALL {
                let iso = ops::matte(&mut e, &body, &track, kind);
                let dense = ops::blend_full(&mut e, &dst, &iso, mode, 0.83, at.seed, levels);
                let a = Isolation::new((dst.width, dst.height), &src, at, 1.0).unwrap();
                let b = Isolation::new((dst.width, dst.height), &mask, pos, 0.71).unwrap();
                let (image, origin) = a.masked(&mut e, &dst, b, kind);
                let local = blend_at(&mut e, &dst, (&image, origin), (mode, false), 0.83, at.seed, levels);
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
    fn independent_matte_windows_and_fused_preserve_match_full_passes() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut e = Enc::new(g);
        let mut backdrop = crate::tests::pattern(7, 73, 45);
        for p in backdrop.data.iter_mut().step_by(5) {
            *p = [-0.16, 1.4, 0.22, 0.47];
        }
        let dst = g.upload_image(&backdrop).unwrap();
        // The dense oracle uses separate textures padded with transparent
        // black, so it shares neither the shader offsets nor the fused pass.
        let input = |img: Image, origin: [u32; 2]| {
            let full = img.crop(-i64::from(origin[0]), -i64::from(origin[1]), dst.width, dst.height);
            (g.upload_image(&img).unwrap(), origin, g.upload_image(&full).unwrap())
        };
        let small = input(crate::tests::pattern(3, 23, 18), [50, 27]);
        let broad = input(crate::tests::pattern(9, 73, 45), [0, 0]);
        let other = input(crate::tests::pattern(6, 31, 21), [34, 16]);
        let black = input(Image::new(1, 1), [50, 27]);
        for ((body, a, full_body), (mask, b, full_mask), mode, levels) in [
            (&small, &broad, BlendMode::Screen, None),
            (&broad, &small, BlendMode::Dissolve, Some(255.0)),
            (&other, &small, BlendMode::StencilLuma, None),
            (&small, &other, BlendMode::SilhouetteAlpha, Some(32768.0)),
            (&small, &black, BlendMode::Normal, None),
        ] {
            for kind in MatteKind::ALL {
                let dense = ops::matte(&mut e, full_body, full_mask, kind);
                let kept = ops::preserve(&mut e, &dense, &dst);
                let reference = ops::blend_full(&mut e, &dst, &kept, mode, 0.79, 54, levels);
                let (local, origin) = matte_at(&mut e, (body, *a), (mask, *b), kind);
                let fused = blend_at(&mut e, &dst, (&local, origin), (mode, true), 0.79, 54, levels);
                let expected = e.download(&reference).unwrap();
                let actual = e.download(&fused).unwrap();
                assert_eq!(expected.data.len(), actual.data.len());
                for (i, (p, q)) in expected.data.iter().zip(&actual.data).enumerate() {
                    assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}, {kind:?}, {mode:?}");
                }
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
                        let kept = ops::preserve(e, &iso, &dst);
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
