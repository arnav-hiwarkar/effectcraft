use super::*;
use crate::{Image, NoFootage, RenderOpts, Renderer};

#[test]
fn local_edge_filters_match_uncropped_input_across_scale_and_animation() {
    let (mut p, cid, mut comp) = setup();
    (comp.width, comp.height) = (97, 63);
    let end = Tick::from_seconds_f64(1.0);
    let mut layer = solid(&mut p, &comp, [1.0; 3], 13, 9);
    layer.switches.adjustment = true;
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([2.5, 4.0, 0.0])), Keyframe::new(end, Value::Vec3([53.0, 31.5, 0.0]))];
    layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.0);
    add_effect_200(&mut p, &mut layer, "ec.blur.bilateral", &[("threshold", Value::Scalar(80.0))]);
    layer.props.prop_mut("effects/#1/radius").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(1.25)), Keyframe::new(end, Value::Scalar(7.25))];
    add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut layer, "ec.blur.smart", &[("radius", Value::Scalar(2.5)), ("mode", Value::Enum(2))]);
    // Amount zero clones the image. This unsupported spatial step forces
    // the same placement, effects and blend to run on the entire backdrop.
    let mut full = layer.clone();
    add_effect_200(&mut p, &mut full, "ec.blur.radial", &[("amount", Value::Scalar(0.0))]);
    comp.layers.push(layer.clone());
    *p.comp_mut(cid).unwrap() = comp;
    let comp = p.comp(cid).unwrap();
    for scale in [1.0, 0.5] {
        let renderer = Renderer::new(&p, &NoFootage, RenderOpts { scale, ..Default::default() });
        let (w, h) = crate::frame_size(comp.width, comp.height, scale);
        let mut below = Image::new(w, h);
        for (i, pixel) in below.data.iter_mut().enumerate() {
            let value = |k: usize| ((i * k) % 113) as f32 / 112.0;
            let a = value(17);
            *pixel = [value(31) * a, value(5) * a, value(23) * a, a];
        }
        for t in [Tick::ZERO, end] {
            let ctx = renderer.ctx(cid, comp, t);
            assert!(renderer.adjustment_reach(&ctx, &layer).is_some());
            assert!(renderer.adjustment_reach(&ctx, &full).is_none());
            for mode in [BlendMode::Normal, BlendMode::Screen] {
                layer.blend_mode = mode;
                full.blend_mode = mode;
                let (mut cropped, mut reference) = (below.clone(), below.clone());
                renderer.draw_layer(&ctx, &layer, &mut cropped, false);
                renderer.draw_layer(&ctx, &full, &mut reference, false);
                assert!(reference != below, "test adjustment did not cover any changed pixels");
                assert!(cropped == reference, "scale {scale}, {t:?}, {mode:?}");
            }
        }
    }
}

#[test]
fn smart_edge_only_reads_beyond_coverage_even_with_zero_blur_radius() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 4, 4);
    layer.switches.adjustment = true;
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([10.0, 10.0, 0.0]);
    add_effect_200(&mut p, &mut layer, "ec.blur.smart", &[("radius", Value::Scalar(0.0)), ("mode", Value::Enum(1))]);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = renderer.ctx(cid, &comp, Tick::ZERO);
    let mut image = Image::filled(comp.width, comp.height, [0.0, 0.0, 0.0, 1.0]);
    for y in 0..comp.height {
        image.set(12, y, [1.0; 4]);
    }
    renderer.draw_layer(&ctx, &layer, &mut image, false);
    assert!(image.get(11, 10)[0] > image.get(10, 10)[0]);
}

#[test]
fn one_unsupported_step_invalidates_the_entire_adjustment_crop() {
    let (mut p, cid, comp) = setup();
    let mut base = solid(&mut p, &comp, [1.0; 3], 11, 7);
    base.switches.adjustment = true;
    let mut cases = Vec::new();
    for id in [
        "ec.blur.radial",
        "ec.blur.compound",
        "ec.blur.cameralens",
        "ec.stylize.glow",
        "ec.distort.displacementmap",
        "ec.distort.turbulentdisplace",
        "ec.time.timedisplacement",
        "ec.noise.noise",
    ] {
        for edge in [true, false] {
            let mut layer = base.clone();
            if edge {
                add_effect_200(&mut p, &mut layer, "ec.blur.smart", &[]);
            } else {
                add_effect_200(&mut p, &mut layer, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
            }
            add_effect_200(&mut p, &mut layer, id, &[]);
            add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
            cases.push((id, layer));
        }
    }
    add_effect_200(&mut p, &mut base, "ec.blur.smart", &[]);
    add_effect_200(&mut p, &mut base, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut base, "ec.blur.bilateral", &[]);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = renderer.ctx(cid, &comp, Tick::ZERO);
    assert!(renderer.adjustment_reach(&ctx, &base).is_some());
    for id in ["ec.blur.fastbox", "ec.blur.gaussian", "unknown.neighborhood"] {
        let mut layer = base.clone();
        layer.props.group_mut("effects/#2").unwrap().kind = effectcraft_project::GroupKind::Effect { effect: id.into() };
        cases.push((id, layer));
    }
    for (id, mut layer) in cases {
        assert!(renderer.adjustment_reach(&ctx, &layer).is_none(), "{id}");
        layer.props.group_mut("effects/#2").unwrap().enabled = false;
        assert!(renderer.adjustment_reach(&ctx, &layer).is_some(), "disabled {id}");
    }
    let mut expression = base.clone();
    expression.props.prop_mut("effects/#1/radius").unwrap().expr = Some(effectcraft_project::Expression { enabled: true, text: "time".into() });
    assert!(renderer.adjustment_reach(&ctx, &expression).is_none());
    for bad in [f64::NAN, f64::INFINITY, -1.0, f64::MAX] {
        let mut layer = base.clone();
        layer.props.prop_mut("effects/#3/radius").unwrap().value = Value::Scalar(bad);
        assert!(renderer.adjustment_reach(&ctx, &layer).is_none(), "radius {bad}");
    }
}

#[test]
fn rank_filter_stack_matches_full_backdrop_at_an_edge_and_interior() {
    let (mut p, cid, mut comp) = setup();
    (comp.width, comp.height) = (81, 49);
    let mut layer = solid(&mut p, &comp, [1.0; 3], 13, 9);
    layer.switches.adjustment = true;
    let end = Tick::from_seconds_f64(1.0);
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([2.5, 3.5, 0.0])), Keyframe::new(end, Value::Vec3([41.5, 24.5, 0.0]))];
    add_effect_200(&mut p, &mut layer, "ec.noise.median", &[("radius", Value::Scalar(1.5)), ("operateOnAlpha", Value::Bool(true))]);
    add_effect_200(&mut p, &mut layer, "ec.noise.medianlegacy", &[("radius", Value::Scalar(2.5))]);
    add_effect_200(&mut p, &mut layer, "ec.noise.dustscratches", &[("radius", Value::Scalar(3.0)), ("threshold", Value::Scalar(8.0))]);
    let mut full = layer.clone();
    add_effect_200(&mut p, &mut full, "ec.blur.radial", &[("amount", Value::Scalar(0.0))]);
    comp.layers.push(layer.clone());
    *p.comp_mut(cid).unwrap() = comp;
    let comp = p.comp(cid).unwrap();
    for scale in [1.0, 0.5] {
        let renderer = Renderer::new(&p, &NoFootage, RenderOpts { scale, ..Default::default() });
        let (w, h) = crate::frame_size(comp.width, comp.height, scale);
        let mut below = Image::new(w, h);
        for (i, pixel) in below.data.iter_mut().enumerate() {
            let v = |k: usize| ((i * i + k * i) % 109) as f32 / 108.0;
            let a = v(23);
            *pixel = [v(13) * a, v(5) * a, v(2) * a, a];
        }
        for t in [Tick::ZERO, end] {
            let ctx = renderer.ctx(cid, comp, t);
            assert!(renderer.adjustment_reach(&ctx, &layer).is_some());
            assert!(renderer.adjustment_reach(&ctx, &full).is_none());
            let (mut cropped, mut reference) = (below.clone(), below.clone());
            renderer.draw_layer(&ctx, &layer, &mut cropped, false);
            renderer.draw_layer(&ctx, &full, &mut reference, false);
            assert!(reference != below);
            assert!(cropped == reference, "scale {scale}, {t:?}");
        }
    }
}

#[test]
fn rank_filters_refuse_unknown_support_and_mixed_running_sums_in_either_order() {
    let (mut p, cid, comp) = setup();
    let mut cases = Vec::new();
    for id in ["ec.blur.gaussian", "ec.blur.fastbox", "ec.noise.removegrain", "ec.stylize.glow", "ec.distort.displacementmap"] {
        let median = "ec.noise.median";
        for order in [[median, id], [id, median]] {
            let mut layer = solid(&mut p, &comp, [1.0; 3], 11, 7);
            layer.switches.adjustment = true;
            for effect in order {
                add_effect_200(&mut p, &mut layer, effect, &[]);
            }
            cases.push((order, layer));
        }
    }
    let mut base = solid(&mut p, &comp, [1.0; 3], 11, 7);
    base.switches.adjustment = true;
    add_effect_200(&mut p, &mut base, "ec.noise.dustscratches", &[]);
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = renderer.ctx(cid, &comp, Tick::ZERO);
    for (order, layer) in cases {
        assert!(renderer.adjustment_reach(&ctx, &layer).is_none(), "{order:?}");
    }
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let mut layer = base.clone();
        layer.props.prop_mut("effects/#1/radius").unwrap().value = Value::Scalar(bad);
        assert!(renderer.adjustment_reach(&ctx, &layer).is_none(), "radius {bad}");
    }
}
