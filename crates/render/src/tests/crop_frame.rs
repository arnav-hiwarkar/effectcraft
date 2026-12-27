//! Whole CPU frames, no layer cache. Set EC_CROP_PAIRS to time alternating
//! pairs at 960x540 with --nocapture. Timing never gates a unit test.
use super::*;
use std::time::Instant;

#[test]
fn crop_and_cover_match_full_canvas() {
    let pairs = std::env::var("EC_CROP_PAIRS").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    for scene in ["matte", "inverted-edge", "blur", "rotated-blur", "dense-blur", "covered", "translucent", "rotated-cover", "masked-cover"] {
        let (mut p, cid, mut comp) = setup();
        if pairs > 0 {
            (comp.width, comp.height) = (960, 540);
        }
        let (w, h) = (comp.width, comp.height);
        let mut card = solid(&mut p, &comp, [0.9, 0.3, 0.1], w / 3, h / 3);
        let mut mask = solid(&mut p, &comp, [0.3, 0.8, 0.2], w / 6, h / 5);
        let background = solid(&mut p, &comp, [0.1, 0.2, 0.7], w, h);
        match scene {
            "matte" | "inverted-edge" => {
                mask.switches.video = false;
                let kind = if scene == "matte" {
                    MatteKind::Alpha
                } else {
                    mask.props.prop_mut("transform/position").unwrap().value = Value::Vec3([2.25, 3.75, 0.0]);
                    card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([5.5, 7.25, 0.0]);
                    MatteKind::LumaInverted
                };
                card.track_matte = Some(TrackMatte { layer: mask.id, kind });
                comp.layers.extend([mask, card, background]);
            }
            _ => {
                if !matches!(scene, "blur" | "rotated-blur") {
                    mask = solid(&mut p, &comp, [1.0; 3], w, h);
                } else {
                    mask.props.prop_mut("transform/position").unwrap().value = Value::Vec3([f64::from(w) / 3.0 + 0.25, f64::from(h) / 2.0, 0.0]);
                }
                if scene == "rotated-blur" {
                    mask.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(31.5);
                }
                mask.switches.adjustment = true;
                add_effect(&mut p, &mut mask, "ec.blur.gaussian", [f64::from(w), f64::from(h)], &[("blurriness", Value::Scalar(9.0))]);
                if matches!(scene, "covered" | "translucent" | "rotated-cover" | "masked-cover") {
                    let mut cover = solid(&mut p, &comp, [0.2, 0.6, 0.4], w, h);
                    match scene {
                        "translucent" => cover.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(99.0),
                        "rotated-cover" => cover.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(7.5),
                        "masked-cover" => {
                            // The source fills the frame, but its blurred mask exposes the backdrop.
                            let (w, h) = (f64::from(w), f64::from(h));
                            let rect = ShapePath::rect([w / 2.0 + 0.25, h / 2.0], w * 0.8, h * 0.8);
                            mask_feather::add_mask(&mut p, &mut cover, rect, [4.0, 7.0], false);
                            add_effect(&mut p, &mut cover, "ec.blur.gaussian", [w, h], &[("blurriness", Value::Scalar(3.0))]);
                        }
                        _ => {}
                    }
                    comp.layers.push(cover);
                }
                comp.layers.extend([mask, card, background]);
            }
        }
        *p.comp_mut(cid).unwrap() = comp;
        let render = |reference| {
            let start = Instant::now();
            let mut r = crate::Renderer::new(&p, &crate::NoFootage, Default::default());
            r.full_canvas_reference = reference;
            let frame = r.comp_frame(cid, Tick::ZERO);
            (frame, start.elapsed().as_secs_f64())
        };
        let mut ratios = Vec::new();
        for i in 0..=pairs {
            let (a, b) = if i % 2 == 0 {
                (render(true), render(false))
            } else {
                let b = render(false);
                (render(true), b)
            };
            assert_eq!((a.0.width, a.0.height), (w, h));
            assert_eq!((b.0.width, b.0.height), (w, h));
            assert_eq!(a.0.data.len(), (w * h) as usize);
            assert_eq!(a.0.data.len(), b.0.data.len());
            if i == 0 && matches!(scene, "rotated-cover" | "masked-cover") {
                let pixels = &a.0.data;
                assert!(pixels.iter().any(|p| p[2] > p[1]), "{scene} must expose blue backdrop");
                assert!(pixels.iter().any(|p| p[1] > p[2]), "{scene} must retain green cover");
            }
            if i == 0 && scene == "rotated-blur" {
                // A sharp card has only red values 0.1 and 0.9.
                assert!(a.0.data.iter().any(|p| (0.25..0.75).contains(&p[0])), "blur must mix card and backdrop");
            }
            for (j, (x, y)) in a.0.data.iter().zip(&b.0.data).enumerate() {
                assert_eq!(x.map(f32::to_bits), y.map(f32::to_bits), "{scene} pixel {j}");
            }
            if i > 0 {
                eprintln!("{scene} pair={i} full_s={} default_s={}", a.1, b.1);
                ratios.push(a.1 / b.1);
            }
        }
        if pairs > 0 {
            ratios.sort_by(f64::total_cmp);
            eprintln!("{scene} median={:.3}x", (ratios[(pairs - 1) / 2] + ratios[pairs / 2]) / 2.0);
        }
    }
}
