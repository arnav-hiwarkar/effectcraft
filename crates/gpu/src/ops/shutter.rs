//! Keep each weighted warp local to the union of the samples' support.
//! The last blend still visits every pixel, including transparent stencil
//! misses and canvas pixels needing quantization.

use effectcraft_render::Placement;

use super::{BlendMode, Enc, GpuImage, WarpOptions, WarpPlan, Window, blend_at, blend_full, warp_plan};

struct Shutter {
    origin: [u32; 2],
    size: (u32, u32),
    plans: Vec<WarpPlan>,
}

fn plan(dst: (u32, u32), src: (u32, u32), placement: &Placement, opacity: f32) -> Option<Shutter> {
    let count = placement.matrices.len();
    // The renderer caps shutter sampling at 64. Below 2^23 every
    // half-integer pixel centre has an exact f32 representation.
    if !(1..=64).contains(&count) || !opacity.is_finite() || opacity <= 0.0 || dst.0.max(dst.1) > (1 << 23) {
        return None;
    }
    let weight = (count > 1).then_some(1.0 / count as f32);
    let (mut left, mut top, mut right, mut bottom) = (dst.0, dst.1, 0u32, 0u32);
    let mut plans = Vec::new();
    for matrix in &placement.matrices {
        if !matrix.0.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let opts = WarpOptions { sampling: placement.sampling, mode: BlendMode::Normal, opacity: if count == 1 { opacity } else { 1.0 }, seed: 0 };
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
        if area * 2 >= u64::from(dst.0) * u64::from(dst.1) {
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
    let shutter = plan((dst.width, dst.height), (src.width, src.height), placement, opacity)?;
    let acc = render(e, src, shutter);
    Some(blend_at(e, dst, (&acc.img, acc.origin), mode, opacity, placement.seed, levels))
}

/// A single warp uses its own opacity. A shutter applies opacity only after
/// summing all samples, exactly as place_uploaded does over transparent black.
pub(crate) fn isolate(e: &mut Enc, size: (u32, u32), src: &GpuImage, pl: &Placement, opacity: f32) -> Option<Window> {
    let shutter = plan(size, (src.width, src.height), pl, opacity)?;
    let mut window = render(e, src, shutter);
    if pl.matrices.len() > 1 {
        let clear = e.zeros(window.img.width, window.img.height);
        window.img = blend_full(e, &clear, &window.img, BlendMode::Normal, opacity, pl.seed, None);
    }
    Some(window)
}

fn render(e: &mut Enc, src: &GpuImage, shutter: Shutter) -> Window {
    let Shutter { origin, size: (w, h), plans } = shutter;
    log::trace!(
        target: "effectcraft_gpu",
        "isolated warp {w}x{h} at {origin:?}, {} active samples", plans.len()
    );
    let mut acc = e.image(w, h);
    let mut reduced = Vec::new();
    for mut plan in plans {
        // Adjust only the invocation coordinate. Translating the inverse
        // matrix instead would change rounding at fractional source edges.
        plan.params.u[1][..2].copy_from_slice(&origin);
        let img = plan.prefilter(e, src, &mut reduced);
        let next = e.scratch(w, h);
        e.pixels("warp_blend", &plan.params, img, Some(&acc), &next, None);
        acc = next;
    }
    Window { img: acc, origin }
}

#[cfg(test)]
mod tests {
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_project::MatteKind;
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
            let want = ops::matte(&mut e, &dense, &full_mask, kind);
            let got = ops::matte(&mut e, &crop, &mask, kind);
            assert!(got.img.width < dst.width && got.img.height < dst.height);
            for mode in [BlendMode::Screen, BlendMode::Dissolve, BlendMode::StencilAlpha] {
                let read = |e: &mut Enc, input: &Window| {
                    let out = blend_at(e, &dst, (&input.img, input.origin), mode, 0.81, layer.seed, Some(255.0));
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
                        let iso = ops::matte(e, &Window::full(image.clone()), &Window::full(dst.clone()), MatteKind::LumaInverted);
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
