//! Isolated styled layers must match their full-canvas GPU passes.

use effectcraft_geom::{Mat3, vec2};
use effectcraft_raster::Sampling;
use effectcraft_render::Placement;

use super::*;
use crate::tests::{gpu, pattern};

fn part(src: &GpuImage, x: f64, y: f64) -> Placed {
    let at = Placement {
        sampling: Sampling::Bilinear,
        seed: 724,
        matrices: vec![
            Mat3::translate(vec2(x, y)),
            Mat3::translate(vec2(-200.0, y)), // one miss in the middle
            Mat3::translate(vec2(x + 10.25, y - 3.0)) * Mat3::rotate_deg(13.5),
            Mat3::translate(vec2(x + 18.0, y + 7.0)) * Mat3::scale(vec2(0.25, 0.25)),
        ],
    };
    Placed { src: Some(src.clone()), at, local: Vec::new() }
}

#[test]
fn stroke_and_shadow_match_dense_shutter_before_and_after_the_matte() {
    let Some(gpu) = gpu() else { return };
    let g = gpu.context();
    let mut e = Enc::new(g);
    let size = (193, 109);
    let src = g.upload_image(&pattern(5, 27, 17)).unwrap();
    let shadow = g.upload_image(&pattern(9, 45, 26)).unwrap();
    let ring = g.upload_image(&pattern(6, 31, 21)).unwrap();
    let backdrop = g.upload_image(&pattern(8, size.0, size.1)).unwrap();
    let mask = pattern(4, 19, 25);
    let full_mask = g.upload_image(&mask.crop(-152, -79, size.0, size.1)).unwrap();
    let local_mask = g.upload_image(&mask).unwrap();
    let mut body = part(&src, 158.25, 84.75);
    let mut passes = [
        (part(&shadow, 116.5, 68.875), styles::PassBlend { mode: BlendMode::Dissolve, coverage: styles::PassCoverage::Own }),
        (part(&ring, 156.25, 82.75), styles::PassBlend { mode: BlendMode::DancingDissolve, coverage: styles::PassCoverage::BodyGap }),
    ];
    let samples = body.at.matrices.len();
    let clear = e.zeros(size.0, size.1);
    let dense = average_samples(&mut e, &clear, samples, None, |e, i, img| {
        warp_stack(e, img, &passes, &body, i, BlendMode::Normal, None)
    });
    let [x, y, w, h] = plan_stack(size, samples, &mut passes, &mut body).unwrap();
    assert!(x > 0 && y > 0 && w * h < size.0 * size.1);
    let blank = e.image(w, h);
    let local = average_samples(&mut e, &blank, samples, Some(&blank), |e, i, img| {
        warp_stack(e, img, &passes, &body, i, BlendMode::Normal, Some((&blank, [x, y])))
    });
    let same = |a: &Image, b: &Image| {
        assert_eq!((a.width, a.height), (b.width, b.height));
        for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}");
        }
    };
    let expanded = e.download(&local).unwrap().crop(-i64::from(x), -i64::from(y), size.0, size.1);
    same(&expanded, &e.download(&dense).unwrap());
    for kind in MatteKind::ALL {
        let iso = ops::matte(&mut e, &dense, &full_mask, kind);
        let kept = ops::preserve(&mut e, &iso, &backdrop);
        let reference = ops::blend_full(&mut e, &backdrop, &kept, BlendMode::Screen, 0.72, body.at.seed, Some(255.0));
        let window = ops::matte_at(&mut e, (&local, [x, y]), (&local_mask, [152, 79]), kind);
        let result = ops::blend_at(&mut e, &backdrop, (&window.0, window.1), (BlendMode::Screen, true), 0.72, body.at.seed, Some(255.0));
        same(&e.download(&reference).unwrap(), &e.download(&result).unwrap());
    }
}

#[test]
fn distant_exterior_declines_the_entire_stack_before_installing_local_warps() {
    let Some(gpu) = gpu() else { return };
    let src = gpu.context().upload_image(&pattern(4, 24, 17)).unwrap();
    let mut body = part(&src, 162.0, 90.0);
    let exterior = styles::PassBlend { mode: BlendMode::Screen, coverage: styles::PassCoverage::Own };
    let mut passes = [(part(&src, 156.0, 82.0), exterior), (part(&src, 1.0, 2.0), exterior)];
    assert!(plan_stack((193, 109), body.at.matrices.len(), &mut passes, &mut body).is_none());
    assert!(body.local.is_empty() && passes.iter().all(|(pass, _)| pass.local.is_empty()));
}

#[test]
fn isolated_stroke_without_a_shadow_matches_explicit_clear_rows() {
    let Some(gpu) = gpu() else { return };
    let g = gpu.context();
    let mut e = Enc::new(g);
    let src = g.upload_image(&pattern(3, 29, 19)).unwrap();
    let ring = g.upload_image(&pattern(9, 33, 21)).unwrap();
    let body = part(&src, 26.375, 11.75);
    let clear = e.zeros(73, 45);
    for mode in [BlendMode::Screen, BlendMode::Dissolve, BlendMode::Normal] {
        let passes = [(part(&ring, 24.375, 10.75), styles::PassBlend { mode, coverage: styles::PassCoverage::BodyGap })];
        let reference = warp_stack(&mut e, clear.clone(), &passes, &body, 0, BlendMode::Normal, None);
        let implicit = warp_stack(&mut e, clear.clone(), &passes, &body, 0, BlendMode::Normal, Some((&clear, [0, 0])));
        let want = e.download(&reference).unwrap();
        let got = e.download(&implicit).unwrap();
        assert!(want.data.iter().any(|p| p[3] > 0.0));
        for (i, (p, q)) in want.data.iter().zip(&got.data).enumerate() {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}, {mode:?}");
        }
    }
}
