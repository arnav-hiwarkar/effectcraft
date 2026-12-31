use super::*;
use crate::{EvalCtx, NoFootage, RenderOpts, Renderer};

#[test]
fn solid_geometry_tracks_the_drawn_adaptive_shutter_at_each_scale() {
    let (mut project, id, mut comp) = setup();
    comp.enable_motion_blur = true;
    comp.motion_blur_samples = 2;
    comp.motion_blur_adaptive_limit = 64;
    let mut layer = solid(&mut project, &comp, [1.0; 3], 55, 33);
    layer.switches.motion_blur = true;
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(comp.frame_rate.tick_of(2), Value::Vec3([128.0, 0.0, 0.0]))];
    let ctx = EvalCtx::new(&project, id, &comp, comp.frame_rate.tick_of(1));
    let samples = |scale| {
        let r = Renderer::new(&project, &NoFootage, RenderOpts { scale, motion_blur: true, ..Default::default() });
        let source = r.layer_source(&ctx, &layer).unwrap();
        let actual = r.placement(&ctx, &layer, &source);
        let planned = r.plain_solid_placement(&ctx, &layer).unwrap();
        assert_eq!(planned.matrices, actual.matrices);
        planned.matrices.len()
    };
    assert!(samples(1.0) > samples(0.25));
}

#[test]
fn stationary_placement_still_follows_a_parent_or_separated_position() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut parent = solid(&mut p, &comp, [1.0; 3], 10, 10);
    let mut child = solid(&mut p, &comp, [1.0; 3], 10, 10);
    child.switches.motion_blur = true;
    let end = Tick::from_seconds_f64(1.0);
    parent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(end, Value::Vec3([180.0, 0.0, 0.0]))];
    let parent_id = parent.id;
    comp.layers.push(parent);
    let mut x = Ids(&mut p.next_id).prop("positionX", "X Position", Value::Scalar(0.0));
    x.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(180.0))];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    let buf = r.layer_source(&ctx, &child).unwrap();
    let samples = |layer: &effectcraft_project::Layer| r.placement(&ctx, layer, &buf).matrices.len();
    crate::layers::WINDOW_MATRICES.set(0);
    assert_eq!(samples(&child), 1);
    assert_eq!(crate::layers::WINDOW_MATRICES.get(), 1, "only the center matrix, no travel probes");
    let overrides = [crate::PropertyOverride {
        layer: child.id,
        prop: child.props.prop("transform/rotation").unwrap().uid,
        value: Value::Scalar(0.0),
        keys: x.keys.clone(),
        font: false,
    }];
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    assert!(r.placement(&instance, &child, &buf).matrices.len() > 1);
    child.parent = Some(parent_id);
    assert!(samples(&child) > 1);
    child.parent = None;
    child.props.sub_mut("transform").unwrap().children.push(x.into());
    assert!(samples(&child) > 1);
}

#[test]
fn shutter_distinguishes_placement_from_animated_or_clock_driven_content() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut shape = build::layer(&mut p, &comp, "shape", LayerSource::Shape, (0, 0), None);
    let mut text = build::layer(&mut p, &comp, "text", LayerSource::Text, (0, 0), None);
    shape.switches.motion_blur = true;
    text.switches.motion_blur = true;
    let keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(90.0))];
    shape.props.prop_mut("transform/rotation").unwrap().keys = keys.clone();
    let mut ids = Ids(&mut p.next_id);
    let mut trim = build::shape_trim(&mut ids, 0.0, 100.0, 0.0);
    trim.prop_mut("end").unwrap().keys = keys;
    let wiggle = build::shape_simple_op(&mut ids, "wiggle").unwrap();
    let selectors = [build::wiggly_selector(&mut ids, "wiggle"), build::expression_selector(&mut ids, "expression")];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    crate::cache::LAYER_KEYS.set(0);
    assert!(r.content_times(&ctx, &shape).is_none());
    assert!(r.content_times(&ctx, &text).is_none());
    assert_eq!(crate::cache::LAYER_KEYS.get(), 0);
    for op in [trim, wiggle] {
        shape.props.sub_mut("contents").unwrap().children = vec![op.into()];
        assert!(r.content_times(&ctx, &shape).is_some());
    }
    for selector in selectors {
        text.props.sub_mut("text").unwrap().children.push(selector.into());
        assert!(r.content_times(&ctx, &text).is_some());
        text.props.sub_mut("text").unwrap().children.pop();
    }
}

#[test]
fn returning_artwork_keeps_the_quarter_shutter_crop_and_distinguishes_a_hold() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = 0.0;
    comp.motion_blur_samples = 5;
    let mut shape = build::layer(&mut p, &comp, "pulse", LayerSource::Shape, (0, 0), None);
    shape.switches.motion_blur = true;
    let quarter = Tick::from_seconds_f64(comp.frame_duration().seconds() / 4.0);
    let mut ids = Ids(&mut p.next_id);
    let mut rect = build::shape_rect(&mut ids, [11.0, 9.0], [0.0; 2], 0.0);
    rect.prop_mut("position").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Vec2([0.0; 2])),
        Keyframe::new(quarter, Value::Vec2([42.0, 0.0])),
        Keyframe::new(quarter + quarter, Value::Vec2([0.0; 2])),
    ];
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    let group = build::shape_group(&mut ids, "pulse", vec![rect, fill]);
    shape.props.sub_mut("contents").unwrap().children.push(group.into());
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    let held = ctx.at(comp.frame_duration());
    let base = |at: &EvalCtx| crate::cache::layer_key(at, &shape, 1.0, false, false).unwrap();
    let frame_key = base(&ctx);
    assert_eq!(frame_key, base(&held));
    crate::cache::LAYER_KEYS.set(0);
    assert_ne!(r.content_key(&ctx, &shape, Some(frame_key)), r.content_key(&held, &shape, Some(frame_key)));
    assert_eq!(crate::cache::LAYER_KEYS.get(), 0, "no rehash of the static artwork and its keyframe history");
    assert!(r.content_times(&held, &shape).is_none());
    let alpha = |at: &EvalCtx, x| {
        let buf = r.masked_source(at, &shape).unwrap();
        let (x, y) = buf.to_px([x, 0.0]);
        buf.img.get(x as i64, y as i64)[3]
    };
    let excursion = alpha(&ctx, 42.0);
    assert!(excursion > 0.0 && excursion < alpha(&ctx, 0.0));
    assert_eq!(alpha(&held, 42.0), 0.0);

    // The entire open shutter now sees the resting rectangle even though
    // the nominal frame is at the peak of the excursion.
    let mut delayed = comp.clone();
    delayed.shutter_phase = 180.0;
    let delayed = EvalCtx::new(&p, cid, &delayed, quarter);
    assert!(alpha(&delayed, 0.0) > 0.99);
    assert_eq!(alpha(&delayed, 42.0), 0.0);
}

#[test]
fn fixed_local_blurs_skip_shutter_keys_but_returning_radii_and_turns_do_not() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = 0.0;
    comp.motion_blur_samples = 5;
    let mut shape = build::layer(&mut p, &comp, "blur", LayerSource::Shape, (0, 0), None);
    shape.switches.motion_blur = true;
    add_effect_200(&mut p, &mut shape, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
    add_effect_200(&mut p, &mut shape, "ec.blur.fastbox", &[("radius", Value::Scalar(2.25))]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    crate::cache::LAYER_KEYS.set(0);
    assert!(r.effect_source_times(&ctx, &shape).is_none());
    assert_eq!(crate::cache::LAYER_KEYS.get(), 0);

    let quarter = Tick::from_seconds_f64(comp.frame_duration().seconds() / 4.0);
    let pulse = |rest, peak| {
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(rest)), Keyframe::new(quarter, Value::Scalar(peak)), Keyframe::new(quarter + quarter, Value::Scalar(rest))]
    };
    let mut turn = shape.clone();
    turn.props.prop_mut("transform/rotation").unwrap().keys = pulse(0.0, 65.0);
    assert!(r.effect_source_times(&ctx, &turn).is_some());
    let effectcraft_project::Node::Group(blur) = &mut shape.props.sub_mut("effects").unwrap().children[1] else { panic!("box blur") };
    blur.prop_mut("radius").unwrap().keys = pulse(2.25, 14.5);
    assert!(r.effect_source_times(&ctx, &shape).unwrap().contains(&quarter));
}

#[test]
fn gpu_identity_adjustment_stops_being_redundant_after_a_blend_change() {
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let background = solid(&mut p, &comp, [0.3; 3], 200, 100);
    let mut adj = solid(&mut p, &comp, [1.0; 3], 100, 50);
    adj.switches.adjustment = true;
    p.comp_mut(cid).unwrap().layers.extend([adj, background]);
    let draws_adjustment = |p: &Project| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts { backend: crate::Backend::Gpu, ..Default::default() });
        r.gpu_export = true;
        let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
        r.gpu_draw_layers(&ctx, (200, 100)).iter().any(|l| l.switches.adjustment)
    };
    assert!(!draws_adjustment(&p));
    p.comp_mut(cid).unwrap().layers[0].blend_mode = BlendMode::Screen;
    assert!(draws_adjustment(&p));
}

#[test]
fn gpu_panels_must_cover_each_pixel_of_an_inset_and_overwrite_its_colour() {
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let background = solid(&mut p, &comp, [0.1; 3], 200, 100);
    let inset = solid(&mut p, &comp, [0.9, 0.2, 0.1], 100, 50);
    let hidden = inset.id;
    let mut panel = |x, y, w, h| {
        let mut l = solid(&mut p, &comp, [0.1, 0.5, 0.7], w, h);
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
        l
    };
    // The inset occupies [50,150) × [25,75). The last panel fills
    // exactly its lower right pixel and cuts away at the next frame.
    let upper = panel(100.0, 49.5, 100, 49);
    let lower = panel(99.5, 74.5, 99, 1);
    let mut corner = panel(149.5, 74.5, 1, 1);
    let reveal = comp.frame_rate.tick_of(1);
    corner.out_point = reveal;
    p.comp_mut(cid).unwrap().layers.extend([corner, lower, upper, inset, background]);
    let draws = |p: &Project, t, export| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts { backend: crate::Backend::Gpu, ..Default::default() });
        r.gpu_cover_union = true;
        r.gpu_export = export;
        let ctx = r.eval_ctx(cid, t).unwrap();
        r.gpu_draw_layers(&ctx, (200, 100)).into_iter().map(|l| l.id).collect::<Vec<_>>()
    };
    let mut expected = draws(&p, Tick::ZERO, false);
    assert!(expected.contains(&hidden));
    expected.retain(|&id| id != hidden);
    assert_eq!(draws(&p, Tick::ZERO, true), expected);
    assert!(draws(&p, reveal, true).contains(&hidden));
    let corner = &mut p.comp_mut(cid).unwrap().layers[0];
    corner.blend_mode = BlendMode::Screen;
    assert!(draws(&p, Tick::ZERO, true).contains(&hidden));
    let corner = &mut p.comp_mut(cid).unwrap().layers[0];
    corner.blend_mode = BlendMode::Normal;
    corner.props.prop_mut("transform/position").unwrap().value = Value::Vec3([149.25, 74.5, 0.0]);
    assert!(draws(&p, Tick::ZERO, true).contains(&hidden));
}

#[test]
fn only_coincident_opaque_solids_skip_sources_during_a_strict_export() {
    use crate::pipeline::MASKED_SOURCE_BUILDS;
    use effectcraft_raster::Pack;

    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    p.settings.working_space = None;
    p.settings.blend_linear = false;
    let mut front = solid(&mut p, &comp, [0.9, 0.1, 0.2], 70, 46);
    let middle = solid(&mut p, &comp, [0.3, 0.8, 0.2], 70, 46);
    let back = solid(&mut p, &comp, [0.1, 0.4, 0.7], 70, 46);
    let reveal = comp.frame_rate.tick_of(1);
    front.out_point = reveal;
    p.comp_mut(cid).unwrap().layers.extend([front, middle, back]);

    let draw = |p: &Project, t, builds: usize| {
        let reference = Renderer::new(p, &NoFootage, RenderOpts::default()).comp_frame_cpu(cid, t);
        let failure = Default::default();
        let cache = crate::LayerCache::new(1 << 20);
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.job = Some(1);
        r.vector_failure = Some(&failure);
        r.cache = Some(&cache);
        MASKED_SOURCE_BUILDS.set(0);
        let actual = r.comp_frame_cpu(cid, t);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), builds);
        assert_eq!(actual.data.len(), reference.data.len());
        assert!(actual.data.iter().zip(&reference.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
        assert_eq!(r.comp_frame_cpu_packed(cid, t, Pack::Straight), reference.packed(Pack::Straight));
        actual
    };
    let covered = draw(&p, Tick::ZERO, 1);
    assert_eq!(covered.get(0, 0)[3], 0.0);
    assert_ne!(covered.get(100, 50), draw(&p, reveal, 1).get(100, 50));

    for (x, opacity) in [(101.0, 100.0), (100.25, 100.0), (100.0, 60.0)] {
        let mut other = p.clone();
        let front = &mut other.comp_mut(cid).unwrap().layers[0];
        front.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
        front.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        assert_ne!(draw(&other, Tick::ZERO, 3).data, covered.data);
    }
    let mut wider = p.clone();
    let bottom = solid(&mut wider, &comp, [0.1, 0.4, 0.7], 72, 46);
    wider.comp_mut(cid).unwrap().layers[2] = bottom;
    assert_ne!(draw(&wider, Tick::ZERO, 3).data, covered.data);
    let mut duplicate = p.clone();
    duplicate.comp_mut(cid).unwrap().layers[1].id = p.comp(cid).unwrap().layers[0].id;
    assert_eq!(draw(&duplicate, Tick::ZERO, 3).data, covered.data);

    let failure = Default::default();
    let profile = Default::default();
    let reads = crate::reads::ReadLog::new();
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.job = Some(1);
    r.vector_failure = Some(&failure);
    r.profile = Some(&profile);
    assert_eq!(r.comp_frame_cpu(cid, Tick::ZERO).data, covered.data);
    assert_eq!(profile.lock().unwrap().len(), 3);
    r.profile = None;
    r.reads = Some(&reads);
    MASKED_SOURCE_BUILDS.set(0);
    assert_eq!(r.comp_frame_cpu(cid, Tick::ZERO).data, covered.data);
    assert_eq!(MASKED_SOURCE_BUILDS.get(), 3);
}

#[test]
fn only_a_full_plain_cover_can_hide_generated_blur_margins() {
    use crate::pipeline::MASKED_SOURCE_BUILDS;

    let (mut project, cid, comp) = setup();
    project.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    project.settings.working_space = None;
    project.settings.blend_linear = false;
    let front = solid(&mut project, &comp, [0.25, 0.5, 0.75], 200, 100);
    let small = solid(&mut project, &comp, [0.25, 0.5, 0.75], 40, 24);
    let mut back = solid(&mut project, &comp, [0.9, 0.1, 0.0], 40, 24);
    add_effect(&mut project, &mut back, "ec.blur.gaussian", [40.0, 24.0], &[("blurriness", Value::Scalar(6.0))]);
    let mut middle = solid(&mut project, &comp, [0.25, 0.8, 0.0], 40, 24);
    add_effect(&mut project, &mut middle, "ec.blur.fastbox", [40.0, 24.0], &[("radius", Value::Scalar(3.0))]);
    project.comp_mut(cid).unwrap().layers.extend([front, middle, back]);
    let draw = |p: &Project, builds: usize| {
        let expected = Renderer::new(p, &NoFootage, RenderOpts::default()).comp_frame_cpu(cid, Tick::ZERO);
        let failure = Default::default();
        let cache = crate::LayerCache::new(1 << 20);
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.job = Some(1);
        r.vector_failure = Some(&failure);
        r.cache = Some(&cache);
        MASKED_SOURCE_BUILDS.set(0);
        let actual = r.comp_frame_cpu(cid, Tick::ZERO);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), builds);
        assert_eq!(actual.data, expected.data);
        actual
    };
    draw(&project, 1);
    let mut translucent = project.clone();
    translucent.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(75.0);
    draw(&translucent, 3);
    let mut filtered = project.clone();
    let mut top = filtered.comp(cid).unwrap().layers[0].clone();
    add_effect(&mut filtered, &mut top, "ec.blur.fastbox", [200.0, 100.0], &[("radius", Value::Scalar(1.5))]);
    filtered.comp_mut(cid).unwrap().layers[0] = top;
    draw(&filtered, 3);
    project.comp_mut(cid).unwrap().layers[0] = small;
    // Even identical source rectangles cannot hide the blur outside them.
    assert!(draw(&project, 3).get(79, 50)[3] > 0.0);
}

#[test]
fn a_panel_seam_controls_both_precomp_demand_and_the_entire_blur_halo() {
    let (mut project, id, comp) = setup();
    project.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let mut inner = comp.clone();
    inner.layers.push(solid(&mut project, &comp, [0.8, 0.2, 0.6], 200, 100));
    let item = project.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let nested = build::layer(&mut project, &comp, "Nested", LayerSource::Comp { item }, (200, 100), None);
    let mut blur = solid(&mut project, &comp, [0.2, 0.9, 0.4], 40, 24);
    add_effect(&mut project, &mut blur, "ec.blur.gaussian", [40.0, 24.0], &[("blurriness", Value::Scalar(6.0))]);
    let mut left = solid(&mut project, &comp, [0.3; 3], 100, 100);
    left.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
    let right = solid(&mut project, &comp, [0.6; 3], 102, 100);
    let mut badge = solid(&mut project, &comp, [0.7; 3], 40, 30);
    badge.props.prop_mut("transform/position").unwrap().value = Value::Vec3([40.0, 40.0, 0.0]);
    // A lower opaque base already hides one layer. That cut alone still
    // leaves the nested picture and blur live.
    let base = solid(&mut project, &comp, [0.5; 3], 200, 100);
    let bottom = solid(&mut project, &comp, [0.1; 3], 20, 20);
    project.comp_mut(id).unwrap().layers.extend([badge, right, left, blur, nested, base, bottom]);
    let times = [Tick::ZERO, comp.frame_duration()];
    // With a gap, summed area still exceeds the canvas. Only the union
    // distinguishes it from an overlap. Fractional edges need the warp.
    for (x, opacity, hidden) in [(151.0, 100.0, 4), (150.0, 100.0, 4), (152.0, 100.0, 1), (150.5, 100.0, 1), (151.0, 99.0, 1)] {
        let panel = &mut project.comp_mut(id).unwrap().layers[1];
        panel.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
        panel.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        let cache = crate::LayerCache::default();
        let failure = Default::default();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
        (r.job, r.cache, r.vector_failure) = (Some(1), Some(&cache), Some(&failure));
        let ctx = r.ctx(id, project.comp(id).unwrap(), Tick::ZERO);
        assert_eq!(r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100)), hidden);
        assert_eq!(r.shared_nested(id, &times).is_empty(), hidden > 1);
        assert_eq!(r.comp_frame_cpu(id, Tick::ZERO), every_layer_drawn(&project, id, Tick::ZERO));
    }
}

#[test]
fn a_parent_opens_the_panel_seam_during_a_clipped_shutter() {
    let (mut p, id, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let mut inner = comp.clone();
    inner.layers.push(solid(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100));
    let item = p.add_item("Red", Label::Red, None, ItemKind::Comp(inner.into()));
    let back = build::layer(&mut p, &comp, "Backdrop", LayerSource::Comp { item }, (200, 100), None);
    let mut left = solid(&mut p, &comp, [0.0; 3], 100, 100);
    let mut right = solid(&mut p, &comp, [0.0; 3], 100, 100);
    left.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
    right.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
    // The parent is the identity at the frame tick. Neither panel has keys.
    let mut parent = solid(&mut p, &comp, [0.0; 3], 200, 100);
    parent.switches.video = false;
    parent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([100.0, 50.0, 0.0])), Keyframe::new(comp.frame_duration(), Value::Vec3([124.0, 50.0, 0.0]))];
    let parent_id = parent.id;
    let c = p.comp_mut(id).unwrap();
    c.enable_motion_blur = true;
    c.shutter_angle = 360.0;
    c.shutter_phase = 0.0;
    c.layers.extend([right, left, back, parent]);
    let clip = crate::color::PxRect { x0: 97, y0: 47, x1: 106, y1: 54 };
    for moving in [false, true] {
        let panel = &mut p.comp_mut(id).unwrap().layers[0];
        panel.parent = moving.then_some(parent_id);
        panel.switches.motion_blur = moving;
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        r.job = Some(1);
        r.clip = Some(clip);
        let ctx = r.ctx(id, p.comp(id).unwrap(), Tick::ZERO);
        assert_eq!(r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100)), usize::from(!moving));
        let expected = every_layer_drawn(&p, id, Tick::ZERO).crop(97, 47, 9, 7);
        let actual = r.comp_frame_cpu(id, Tick::ZERO);
        assert_eq!(actual, expected);
        assert_eq!(actual.get(3, 3)[0] > actual.get(2, 3)[0], moving);
    }
}

fn shape_under_panels() -> (Project, ItemId) {
    let (mut p, id, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let mut shape = build::layer(&mut p, &comp, "Artwork", LayerSource::Shape, (0, 0), None);
    let mut ids = Ids(&mut p.next_id);
    let rect = build::shape_rect(&mut ids, [40.0, 30.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
    shape.props.sub_mut("contents").unwrap().children.push(group.into());
    let mut left = solid(&mut p, &comp, [0.2; 3], 100, 100);
    left.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, 0.0]);
    let right = solid(&mut p, &comp, [0.4; 3], 100, 100);
    p.comp_mut(id).unwrap().layers.extend([right, left, shape]);
    (p, id)
}

#[test]
fn keyed_panels_skip_the_shape_only_while_the_seam_is_closed() {
    use crate::pipeline::MASKED_SOURCE_BUILDS;

    let (mut p, id) = shape_under_panels();
    let comp = p.comp_mut(id).unwrap();
    let reveal = comp.frame_duration();
    let position = |x| Value::Vec3([x, 50.0, 0.0]);
    comp.layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, position(150.0)), Keyframe::new(reveal, position(151.0))];

    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.job = Some(1);
    for (t, covered) in [(Tick::ZERO, true), (reveal, false), (Tick::ZERO, true)] {
        let reference = every_layer_drawn(&p, id, t);
        let mut draw = |enabled| {
            r.animated_panel_cover = enabled;
            MASKED_SOURCE_BUILDS.set(0);
            let image = r.comp_frame_cpu(id, t);
            assert_eq!(image, reference);
            assert!(image.data.iter().zip(&reference.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
            MASKED_SOURCE_BUILDS.get()
        };
        let baseline = draw(false);
        let trial = draw(true);
        if covered {
            assert!(trial < baseline);
        } else {
            assert_eq!(trial, baseline);
            assert!(reference.get(100, 50)[3] > reference.get(100, 0)[3]);
        }
    }
}

#[test]
fn keyed_panel_cover_declines_fades_shutters_and_expressions() {
    let (mut p, id) = shape_under_panels();
    let comp = p.comp_mut(id).unwrap();
    let fade = comp.frame_duration();
    let right = &mut comp.layers[0];
    right.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 50.0, 0.0]);
    right.props.prop_mut("transform/opacity").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.0)), Keyframe::new(fade, Value::Scalar(99.0))];
    let hidden = |p: &Project, t| {
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.job = Some(1);
        r.animated_panel_cover = true;
        let ctx = r.ctx(id, p.comp(id).unwrap(), t);
        assert_eq!(r.comp_frame_cpu(id, t), every_layer_drawn(p, id, t));
        r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100))
    };
    assert!(hidden(&p, Tick::ZERO) > 0);
    assert_eq!(hidden(&p, fade), 0);
    p.comp_mut(id).unwrap().layers[0].switches.motion_blur = true;
    assert_eq!(hidden(&p, Tick::ZERO), 0);
    let right = &mut p.comp_mut(id).unwrap().layers[0];
    right.switches.motion_blur = false;
    right.props.prop_mut("transform/opacity").unwrap().expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
    assert_eq!(hidden(&p, Tick::ZERO), 0);
}

#[test]
fn plain_shape_under_static_panels_reappears_through_a_single_column() {
    let (mut p, id) = shape_under_panels();
    let layers = &p.comp(id).unwrap().layers;
    let right = layers[0].clone();
    let mut matted = right.clone();
    matted.track_matte = Some(TrackMatte { layer: layers[2].id, kind: MatteKind::Alpha });
    let mut blurred = right.clone();
    add_effect(&mut p, &mut blurred, "ec.blur.gaussian", [100.0, 100.0], &[("blurriness", Value::Scalar(6.0))]);
    let mut screen = right.clone();
    screen.blend_mode = BlendMode::Screen;
    let cases = [
        (right.clone(), 150.0, true),
        (right.clone(), 151.0, false),
        (right, 150.5, false),
        (screen, 150.0, false),
        (matted, 150.0, false),
        (blurred, 150.0, false),
    ];
    for (mut panel, x, covers) in cases {
        panel.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
        p.comp_mut(id).unwrap().layers[0] = panel;
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.job = Some(1);
        let ctx = r.ctx(id, p.comp(id).unwrap(), Tick::ZERO);
        let hidden = r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100));
        assert_eq!(hidden, usize::from(covers));
        let actual = r.comp_frame_cpu(id, Tick::ZERO);
        assert_eq!(actual, every_layer_drawn(&p, id, Tick::ZERO));
        if x == 151.0 {
            assert!(actual.get(100, 50)[3] > actual.get(100, 0)[3]);
        }
    }
}

#[test]
fn an_opaque_solid_cannot_hide_a_required_movie_failure() {
    use effectcraft_project::{Footage, FootageKind};
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let size = (comp.width, comp.height);
    let cover = solid(&mut p, &comp, [1.0; 3], size.0, size.1);
    let movie = Footage {
        path: "missing.mp4".into(),
        kind: FootageKind::Video,
        has_video: true,
        width: size.0,
        height: size.1,
        duration: comp.duration,
        frame_rate: comp.frame_rate,
        ..Default::default()
    };
    let item = p.add_item("Missing", Label::Aqua, None, ItemKind::Footage(movie));
    let back = build::layer(&mut p, &comp, "Missing", LayerSource::Footage { item }, size, None);
    p.comp_mut(cid).unwrap().layers.extend([cover, back]);
    let failure = Default::default();
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.job = Some(1);
    r.vector_failure = Some(&failure);
    let image = r.comp_frame_cpu(cid, Tick::ZERO);
    assert_eq!(image.get(0, 0)[3], 1.0);
    assert!(failure.get().is_some_and(|why| why.contains("missing.mp4")));
}

#[test]
fn adjacent_box_blurs_share_only_matching_pixels_and_keep_separate_placements() {
    use crate::pipeline::MASKED_SOURCE_BUILDS;
    let (mut p, cid, comp) = setup();
    let mut bottom = solid(&mut p, &comp, [0.2, 0.4, 0.8], 24, 24);
    let mut top = build::layer(&mut p, &comp, "copy", bottom.source.clone(), (24, 24), None);
    for layer in [&mut bottom, &mut top] {
        add_effect(&mut p, layer, "ec.blur.fastbox", [24.0; 2], &[("radius", Value::Scalar(2.25))]);
    }
    top.props.prop_mut("transform/position").unwrap().value = Value::Vec3([40.5, 50.0, 0.0]);
    top.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    let replacement = solid(&mut p, &comp, [1.0; 3], 24, 24);
    p.comp_mut(cid).unwrap().layers.extend([top, bottom]);
    let draw = |p: &Project| {
        let cache = crate::LayerCache::new(0);
        MASKED_SOURCE_BUILDS.set(0);
        let img = render_cached(p, cid, Tick::ZERO, Some(&cache));
        assert_eq!(cache.stats().entries, 0);
        (img, MASKED_SOURCE_BUILDS.get())
    };
    let (shared, builds) = draw(&p);
    assert_eq!(builds, 1);
    assert!(shared.get(40, 50)[3] > 0.0 && shared.get(40, 50)[3] < shared.get(100, 50)[3]);
    // Profiling takes the ordinary per-layer path.
    let profile = Default::default();
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.profile = Some(&profile);
    assert_eq!(shared.data, r.comp_frame(cid, Tick::ZERO).data);
    for (name, value) in
        [("radius", Value::Scalar(2.75)), ("iterations", Value::Scalar(1.0)), ("dimensions", Value::Enum(1)), ("repeatEdge", Value::Bool(true))]
    {
        let mut other = p.clone();
        other.comp_mut(cid).unwrap().layers[0].props.prop_mut(&format!("effects/#1/{name}")).unwrap().value = value;
        let (different, builds) = draw(&other);
        assert_eq!(builds, 2, "{name}");
        assert!(different.data != shared.data, "{name}");
    }
    p.comp_mut(cid).unwrap().layers[0].switches.effects = false;
    assert_eq!(draw(&p).1, 2);
    p.comp_mut(cid).unwrap().layers[0].switches.effects = true;
    p.comp_mut(cid).unwrap().layers[0].source = replacement.source;
    assert_eq!(draw(&p).1, 2);
}

#[test]
fn reused_placement_matches_identity_parent_through_clipping_and_shutter_sampling() {
    for (x, mode, moving) in [(40.0, BlendMode::Normal, false), (40.25, BlendMode::Normal, false), (40.25, BlendMode::Dissolve, true)] {
        let (mut p, cid, comp) = setup();
        p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
        let mut layer = solid(&mut p, &comp, [0.33, 0.7, 0.11], 24, 12);
        layer.blend_mode = mode;
        layer.switches.motion_blur = moving;
        let position = layer.props.prop_mut("transform/position").unwrap();
        position.value = Value::Vec3([x, 50.0, 0.0]);
        if moving {
            position.keys = vec![
                Keyframe::new(Tick::ZERO, Value::Vec3([x - 40.0, 50.0, 0.0])),
                Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([x + 40.0, 50.0, 0.0])),
            ];
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(60.0);
        }
        let mut parent = solid(&mut p, &comp, [0.0; 3], comp.width, comp.height);
        parent.switches.video = false;
        let parent_id = parent.id;
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.extend([layer, parent]);
        let draw = |p: &Project| {
            let opts = RenderOpts { motion_blur: true, roi: Some([40.0, 40.0, 24.0, 20.0]), ..Default::default() };
            Renderer::new(p, &NoFootage, opts).comp_frame(cid, Tick::from_seconds_f64(0.5))
        };
        crate::layers::WINDOW_MATRICES.set(0);
        let plain = draw(&p);
        if !moving {
            assert_eq!(crate::layers::WINDOW_MATRICES.get(), 1, "bounds and warp share the same matrix");
        }
        assert!(plain.data.iter().any(|px| px[3] > 0.0));
        p.comp_mut(cid).unwrap().layers[0].parent = Some(parent_id);
        assert_eq!(plain.data, draw(&p).data);
    }
}

#[test]
fn odd_rotated_damage_includes_every_pose_and_refuses_camera_crossings() {
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::{Sampling, WarpOpts, composite_warp};

    let buf = crate::Buf { img: crate::Image::filled(17, 9, [1.0; 4]), offset: [0.0; 2], scale: 1.0 };
    let (w, h) = (103, 71);
    let poses = [
        Mat3::translate(vec2(2.25, 7.5)) * Mat3::rotate_deg(89.999),
        Mat3::translate(vec2(79.5, 68.75)) * Mat3::rotate_deg(-42.5) * Mat3::scale(vec2(-1.25, 0.75)),
    ];
    let mut at = crate::Placement { matrices: poses.to_vec(), sampling: Sampling::Bicubic, seed: 0 };
    let rect = crate::layers::land_rect(&at, &buf, w, h);
    assert!(rect.x1 < w || rect.y1 < h);
    for pose in poses {
        let mut image = crate::Image::new(w, h);
        composite_warp(&mut image, &buf.img, &pose, &WarpOpts { sampling: at.sampling, ..Default::default() });
        assert!(image.data.iter().any(|p| p[3] > 0.0));
        for (i, px) in image.data.iter().enumerate().filter(|(_, p)| p[3] > 0.0) {
            let (x, y) = (i as u32 % w, i as u32 / w);
            assert!((rect.x0..rect.x1).contains(&x) && (rect.y0..rect.y1).contains(&y), "{px:?} at {x},{y}");
        }
    }
    for depth in [[-1.0, 0.0, 17.0], [-1.0, 0.0, 8.0], [f64::INFINITY, 0.0, 1.0]] {
        at.matrices.push(Mat3([[1.0, 0.0, 1.0], [0.0, 1.0, 1.0], depth]));
        let r = crate::layers::land_rect(&at, &buf, w, h);
        assert_eq!([r.x0, r.y0, r.x1, r.y1], [0, 0, w, h]);
        at.matrices.pop();
    }
}

#[test]
fn a_small_rotating_shutter_keeps_the_byte_backdrop_until_movie_packing() {
    use crate::canvas::Canvas;
    use effectcraft_raster::Pack;
    use std::sync::Arc;

    let (mut p, cid, mut comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    p.settings.working_space = None;
    p.settings.blend_linear = false;
    comp.enable_motion_blur = true;
    (comp.width, comp.height) = (321, 193);
    let mut layer = solid(&mut p, &comp, [0.2, 0.9, 0.7], 15, 11);
    layer.switches.motion_blur = true;
    layer.switches.sampling = effectcraft_project::Sampling::Bicubic;
    layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(64.0);
    layer.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([-125.0, 90.0, 100.0]);
    let end = Tick::from_seconds_f64(1.0);
    layer.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(410.0))];
    add_effect(&mut p, &mut layer, "ec.blur.gaussian", [15.0, 11.0], &[("blurriness", Value::Scalar(2.0))]);
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    let base = Arc::new(vec![[23, 57, 19, 113]; (comp.width * comp.height) as usize]);
    let profile = Default::default();
    for (x, shared) in [(122.25, true), (319.5, false)] {
        layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 66.75, 0.0]);
        for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
            layer.blend_mode = mode;
            let draw = |immediate: bool| {
                let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
                if immediate {
                    r.profile = Some(&profile);
                }
                let mut canvas = if shared { Canvas::shared(comp.width, comp.height, base.clone()).unwrap() } else { Canvas::new(comp.width, comp.height) };
                let left = r.draw_layer_reusing(&ctx, &layer, &mut canvas, !shared, &mut None);
                assert_eq!(left, crate::color::Region::Empty);
                assert_eq!(canvas.byte_rows(Pack::Straight).is_some(), !immediate);
                canvas
            };
            let expected = draw(true).finish();
            assert!(expected.data.iter().any(|p| p[3] > 0.5));
            assert_eq!(draw(false).finish().data, expected.data, "{mode:?} at {x}");
            assert_eq!(draw(false).pack(Pack::Straight), expected.packed(Pack::Straight), "{mode:?} at {x}");
        }
    }
}

#[test]
fn a_blurred_layer_leaves_only_where_it_lands_to_requantise() {
    use crate::color::Region;

    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut parent = solid(&mut p, &comp, [1.0; 3], 10, 10);
    let mut layer = solid(&mut p, &comp, [1.0, 0.5, 0.0], 20, 10);
    layer.switches.motion_blur = true;
    let end = Tick::from_seconds_f64(1.0);
    parent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(end, Value::Vec3([180.0, 40.0, 0.0]))];
    layer.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(300.0))];
    let parent_id = parent.id;
    comp.layers.push(parent);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    let grey = crate::Image::filled(200, 100, [51.0 / 255.0, 51.0 / 255.0, 51.0 / 255.0, 1.0]);
    for parent in [None, Some(parent_id)] {
        layer.parent = parent;
        for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
            layer.blend_mode = mode;
            let mut image = grey.clone();
            let Region::Rect(left) = r.draw_layer(&ctx, &layer, &mut image, false) else { panic!("{mode:?} {parent:?}: the whole canvas") };
            let left = left.clamp_to(200, 100);
            assert!((left.x1 - left.x0) * (left.y1 - left.y0) < 200 * 100 / 4, "{mode:?} {parent:?}: {left:?}");
            assert_ne!(image, grey, "{mode:?} {parent:?}: it lands on the canvas");
            for (i, (now, before)) in image.data.iter().zip(&grey.data).enumerate() {
                let (x, y) = (i as u32 % 200, i as u32 / 200);
                assert!(now == before || (left.x0..left.x1).contains(&x) && (left.y0..left.y1).contains(&y), "{mode:?} {parent:?}: {x}, {y} outside {left:?}");
            }
        }
    }
}

#[test]
fn a_small_matted_or_preserving_layer_matches_the_whole_canvas_bit_for_bit() {
    let (mut p, cid, comp) = setup();
    let end = Tick::from_seconds_f64(1.0);
    let moving = |[x, y]: [f64; 2]| {
        let at = |t, x, y| Keyframe::new(t, Value::Vec3([x, y, 0.0]));
        vec![at(Tick::ZERO, x, y), at(end, x + 90.0, y + 30.0)]
    };
    let mut matte = solid(&mut p, &comp, [0.1, 0.8, 0.6], 26, 13);
    matte.props.prop_mut("transform/position").unwrap().keys = moving([20.0, 20.0]);
    matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(80.0);
    matte.switches.motion_blur = true;
    let mut fill = solid(&mut p, &comp, [0.25, 0.4, 1.0], 21, 19);
    fill.props.prop_mut("transform/position").unwrap().keys = moving([28.0, 22.0]);
    fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.0);
    let matte_id = matte.id;
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([matte, fill]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
    let mut layer = ctx.comp.layers[1].clone();
    let mut backdrop = crate::Image::new(200, 100);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        let v = (i % 200) as f32 / 200.0;
        *px = [v * 0.5, v * 0.25, 0.1 * v, v];
    }
    for blur in [false, true] {
        layer.switches.motion_blur = blur;
        for kind in [None, Some(MatteKind::Alpha), Some(MatteKind::AlphaInverted), Some(MatteKind::Luma), Some(MatteKind::LumaInverted)] {
            layer.track_matte = kind.map(|kind| TrackMatte { layer: matte_id, kind });
            for preserve in [false, true] {
                layer.preserve_transparency = preserve;
                for mode in [
                    BlendMode::Normal,
                    BlendMode::Screen,
                    BlendMode::Dissolve,
                    BlendMode::StencilAlpha,
                    BlendMode::StencilLuma,
                    BlendMode::SilhouetteAlpha,
                    BlendMode::SilhouetteLuma,
                ] {
                    layer.blend_mode = mode;
                    if kind.is_none() && !preserve {
                        continue;
                    }
                    let (mut actual, mut full) = (backdrop.clone(), backdrop.clone());
                    let mut iso = crate::Image::new(200, 100);
                    let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
                    r.place(&ctx, &layer, &st.body, &mut iso, BlendMode::Normal, 1.0);
                    r.composite_iso(&ctx, &layer, iso, &mut full, ctx.opacity(&layer) as f32);
                    let damage = r.draw_layer(&ctx, &layer, &mut actual, false);
                    if !preserve && matches!(mode, BlendMode::SilhouetteAlpha | BlendMode::SilhouetteLuma) {
                        let crate::color::Region::Rect(rect) = damage else { panic!("expected a local silhouette, got {damage:?}") };
                        assert!((rect.x1 - rect.x0) * (rect.y1 - rect.y0) < 200 * 100 / 4);
                    }
                    assert_ne!(full.data, backdrop.data);
                    assert!(
                        actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)),
                        "blur {blur}, matte {kind:?}, preserve {preserve}, {mode:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn adjustment_reach_composes_axes_and_refuses_a_single_unbounded_step() {
    let (mut p, cid, comp) = setup();
    let mut base = solid(&mut p, &comp, [1.0; 3], 31, 9);
    base.switches.adjustment = true;
    let x = [("blurriness", Value::Scalar(4.0)), ("dimensions", Value::Enum(1))];
    let y = [("radius", Value::Scalar(2.5)), ("iterations", Value::Scalar(3.0)), ("dimensions", Value::Enum(2))];
    let mut horizontal = base.clone();
    add_effect_200(&mut p, &mut horizontal, "ec.blur.gaussian", &x);
    let mut vertical = base.clone();
    add_effect_200(&mut p, &mut vertical, "ec.blur.fastbox", &y);
    let mut mixed = horizontal.clone();
    add_effect_200(&mut p, &mut mixed, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut mixed, "ec.blur.fastbox", &y);
    add_effect_200(&mut p, &mut mixed, "ec.blur.gaussian", &x);
    let reach = |p: &Project, layer: &effectcraft_project::Layer| {
        let r = Renderer::new(p, &NoFootage, RenderOpts { scale: 0.5, ..Default::default() });
        r.adjustment_reach(&EvalCtx::new(p, cid, &comp, Tick::ZERO), layer)
    };
    // The small-sigma Gaussian is a per-pixel kernel; Fast Box is a running
    // sum, so its crop must start at the canvas origin.
    let ([rx, no_y], gaussian_origin) = reach(&p, &horizontal).unwrap();
    let ([no_x, ry], fastbox_origin) = reach(&p, &vertical).unwrap();
    assert!(rx > 0 && no_y == 0 && no_x == 0 && ry > 0 && !gaussian_origin && fastbox_origin);
    assert_eq!(reach(&p, &mixed), Some(([rx * 2, ry], true)));

    // A layer padding rule or a zero default is not proof of a finite adjustment kernel.
    for spec in effectcraft_effects::registry() {
        let id = spec.id;
        if matches!(id, "ec.blur.gaussian" | "ec.blur.fastbox") || !(id.starts_with("ec.blur.") || id.contains("glow") || id.contains("displace")) {
            continue;
        }
        let mut layer = mixed.clone();
        add_effect_200(&mut p, &mut layer, id, &[]);
        add_effect_200(&mut p, &mut layer, "ec.blur.gaussian", &x);
        assert!(reach(&p, &layer).is_none(), "{id} should use the whole backdrop");
    }
}

#[test]
fn adjustment_bounds_fail_closed_on_overflow_and_expression_driven_reach() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 31, 9);
    layer.switches.adjustment = true;
    // Both radii are individually representable. The second would wrap
    // the combined margin back into the visible canvas with unchecked math.
    let large = [("radius", Value::Scalar(2_147_483_648.0)), ("iterations", Value::Scalar(1.0))];
    add_effect_200(&mut p, &mut layer, "ec.blur.fastbox", &large);
    add_effect_200(&mut p, &mut layer, "ec.blur.fastbox", &large);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    assert!(r.adjustment_reach(&ctx, &layer).is_none());
    layer.props.sub_mut("effects").unwrap().sub_mut("ec.blur.fastbox").unwrap().enabled = false;
    assert!(r.adjustment_reach(&ctx, &layer).is_some());
    layer.props.prop_mut("effects/#2/radius").unwrap().expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
    assert!(r.adjustment_reach(&ctx, &layer).is_none());
    layer.switches.effects = false;
    assert_eq!(r.adjustment_reach(&ctx, &layer), Some(([0, 0], false)));
}

#[test]
fn only_the_last_directional_pass_can_drop_the_adjustment_halo() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 7, 5);
    layer.switches.adjustment = true;
    let blur = |a, len| [("direction", Value::Scalar(a)), ("length", Value::Scalar(len))];
    add_effect_200(&mut p, &mut layer, "ec.blur.directional", &blur(81.5, 5.25));
    add_effect_200(&mut p, &mut layer, "ec.blur.directional", &blur(-46.0, 145.5));
    let mut img = crate::Image::new(43, 27);
    for (i, px) in img.data.iter_mut().enumerate() {
        let a = (i * 37 % 1024) as f32 / 1023.0;
        *px = [a, a * a, 0.25 * a, a];
    }
    let buf = crate::Buf { img, offset: [-4.5, 1.25], scale: 1.0 };
    let window = effectcraft_effects::AdjustmentWindow { x: 0, y: 0, canvas_width: 43, output: Some([36, 22, 43, 27]) };
    for terminal in [true, false] {
        if !terminal {
            add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
        }
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.fuse_adjustment_roi = false;
        let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
        let full = r.apply_effects(&ctx, &layer, buf.clone(), true);
        let out = r.adjust_window(&ctx, &layer, buf.clone(), window);
        if terminal {
            assert_eq!(out.offset, [buf.offset[0] - 36.0, buf.offset[1] - 22.0]);
            assert_eq!(out.img, full.img.crop(36, 22, 7, 5));
        } else {
            assert_eq!(out.offset, full.offset);
            assert_eq!(out.img, full.img);
        }
    }
}

#[test]
fn fused_adjustment_roi_stops_at_the_last_neighbour_read() {
    let mut img = crate::Image::new(40, 24);
    for (i, px) in img.data.iter_mut().enumerate() {
        let a = (i * 71 % 257) as f32 / 256.0;
        *px = [a * a, a * 0.5, a, a];
    }
    let buf = crate::Buf { img, offset: [-3.5, 2.25], scale: 1.0 };
    use effectcraft_project::BitDepth;
    for (directional, depth) in [(true, BitDepth::Bpc8), (false, BitDepth::Bpc16), (false, BitDepth::Bpc32)] {
        let (mut p, cid, comp) = setup();
        p.settings.bit_depth = depth;
        let mut layer = solid(&mut p, &comp, [1.0; 3], 40, 24);
        layer.switches.adjustment = true;
        let (id, param) = if directional { ("ec.blur.directional", "length") } else { ("ec.blur.fastbox", "radius") };
        for radius in [3.5, 7.25] {
            add_effect_200(&mut p, &mut layer, id, &[(param, Value::Scalar(radius))]);
            add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
        }
        add_effect_200(&mut p, &mut layer, "ec.color.tint", &[]);
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
        r.fuse_adjustment_roi = false;
        let full = r.apply_effects(&ctx, &layer, buf.clone(), true);
        r.fuse_adjustment_roi = true;
        for [x, y] in [[3, 2], [16, 0], [32, 18]] {
            let window = effectcraft_effects::AdjustmentWindow { x: 0, y: 0, canvas_width: 40, output: Some([x, y, 40, 24]) };
            let out = r.adjust_window(&ctx, &layer, buf.clone(), window);
            // At 60% coverage the extra box crop pays only when it also saves quantization work.
            if directional || x == 32 || (x == 16 && depth == BitDepth::Bpc16) {
                assert_eq!(out.offset, [buf.offset[0] - f64::from(x), buf.offset[1] - f64::from(y)]);
                assert_eq!(out.img, full.img.crop(i64::from(x), i64::from(y), 40 - x, 24 - y));
            } else {
                assert_eq!(out.offset, full.offset);
                assert_eq!(out.img, full.img);
            }
        }
    }
}

#[test]
fn linear_blend_converts_the_covered_output_of_local_and_full_input_stacks() {
    let (mut p, cid, comp) = setup();
    p.settings.blend_linear = true;
    let mut backdrop = crate::Image::new(200, 100);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        let v = ((i * 37 + i / 200) % 1024) as f32 / 1023.0;
        *px = [0.4 * v, 0.17 * v, 0.08, 0.5];
    }
    for (glow, directional) in [(false, false), (true, false), (false, true)] {
        let mut small = solid(&mut p, &comp, [1.0; 3], 32, 10);
        small.props.prop_mut("transform/position").unwrap().value = Value::Vec3([168.0, 74.0, 0.0]);
        let mut whole = solid(&mut p, &comp, [1.0; 3], 200, 100);
        for layer in [&mut small, &mut whole] {
            layer.switches.adjustment = true;
            if glow {
                add_effect_200(&mut p, layer, "ec.stylize.glow", &[("threshold", Value::Scalar(12.0))]);
            } else if directional {
                add_effect_200(&mut p, layer, "ec.blur.directional", &[("direction", Value::Scalar(42.5)), ("length", Value::Scalar(25.25))]);
            } else {
                for (dim, radius) in [(1, 4.0), (2, 2.0)] {
                    add_effect_200(&mut p, layer, "ec.blur.gaussian", &[("dimensions", Value::Enum(dim)), ("blurriness", Value::Scalar(radius))]);
                }
            }
        }
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
        assert!(r.pipe.to_blend().is_some());
        for mode in [BlendMode::Normal, BlendMode::Screen] {
            whole.blend_mode = mode;
            small.blend_mode = mode;
            let mut reference = backdrop.clone();
            let mut actual = backdrop.clone();
            r.draw_layer(&ctx, &whole, &mut reference, false);
            r.draw_layer(&ctx, &small, &mut actual, false);
            assert_ne!(actual.data, backdrop.data);
            for (i, &pixel) in actual.data.iter().enumerate() {
                let (x, y) = (i % 200, i / 200);
                let expected = if (152..184).contains(&x) && (69..79).contains(&y) { reference.data[i] } else { backdrop.data[i] };
                assert_eq!(pixel, expected, "glow {glow}, directional {directional}, {mode:?}, ({x},{y})");
            }
        }
    }
}

#[test]
fn clipped_fill_and_matte_shutters_keep_separate_origins_and_blurred_edges() {
    use crate::color::PxRect;
    use effectcraft_project::BitDepth;
    use effectcraft_raster::Pack;

    let (mut p, cid, comp) = setup();
    let end = Tick::from_seconds_f64(1.0);
    let mut fill = solid(&mut p, &comp, [0.75, 0.25, 0.5], 179, 93);
    let mut matte = solid(&mut p, &comp, [0.2, 0.8, 0.7], 39, 17);
    let back = solid(&mut p, &comp, [0.1, 0.2, 0.3], 200, 100);
    fill.switches.motion_blur = true;
    fill.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([15.0, 10.0, 0.0])), Keyframe::new(end, Value::Vec3([180.0, 85.0, 0.0]))];
    fill.blend_mode = BlendMode::Screen;
    fill.preserve_transparency = true;
    matte.switches.video = false;
    matte.switches.motion_blur = true;
    matte.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([150.0, 82.0, 100.0]);
    matte.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(-90.0)), Keyframe::new(end, Value::Scalar(175.0))];
    add_effect_200(&mut p, &mut matte, "ec.blur.gaussian", &[("blurriness", Value::Scalar(5.0)), ("repeatEdge", Value::Bool(false))]);
    let t = Tick::from_seconds_f64(0.5);
    let rect = PxRect { x0: 93, y0: 37, x1: 128, y1: 74 };
    for kind in [MatteKind::Alpha, MatteKind::LumaInverted] {
        fill.track_matte = Some(TrackMatte { layer: matte.id, kind });
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.clear();
        c.layers.extend([matte.clone(), fill.clone(), back.clone()]);
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
            p.settings.bit_depth = depth;
            let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let full = r.comp_frame_cpu(cid, t).crop(93, 37, 35, 37);
            assert!(full.data.iter().any(|px| *px != full.data[0]));
            let actual = r.comp_region(cid, t, rect);
            assert_eq!(actual, full, "{kind:?} {depth:?}");
            assert_eq!(r.comp_region_packed(cid, t, rect, Pack::Straight), full.packed(Pack::Straight));
        }
    }
}

/// Pre-place the matte on the entire canvas for the reference. This avoids
/// sharing either the compact provider or its overlap logic with draw_layer.
#[test]
fn a_large_fill_and_small_moving_matte_match_independent_full_placements() {
    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [0.12, 0.64, 0.33], 19, 11);
    matte.switches.video = false;
    matte.switches.motion_blur = true;
    matte.in_point = Tick::from_seconds_f64(0.1);
    matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(67.0);
    matte.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([-60.5, 48.25, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([189.5, 48.25, 0.0]))];
    let mut fill = solid(&mut p, &comp, [0.7, 0.21, 0.58], 201, 101);
    fill.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.5, 0.0]);
    fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(83.0);
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([matte, fill]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let backdrop = crate::Image::filled(200, 100, [0.08, 0.14, 0.32, 0.63]);
    // Inactive, entirely offscreen, clipped at the left edge, then inside.
    for time in [0.0, 0.12, 0.24, 0.7] {
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(time));
        let provider = &ctx.comp.layers[0];
        let mut mask = crate::Image::new(200, 100);
        if provider.is_active_at(ctx.time) {
            let buf = r.layer_buf(&ctx, provider).unwrap();
            r.place(&ctx, provider, &buf, &mut mask, BlendMode::Normal, ctx.opacity(provider) as f32);
        }
        let mut layer = ctx.comp.layers[1].clone();
        let mut body = crate::Image::new(200, 100);
        let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
        r.place(&ctx, &layer, &st.body, &mut body, BlendMode::Normal, 1.0);
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: provider.id, kind });
            for (mode, preserve) in [(BlendMode::Normal, false), (BlendMode::Screen, true), (BlendMode::Dissolve, false), (BlendMode::StencilAlpha, false)] {
                layer.blend_mode = mode;
                layer.preserve_transparency = preserve;
                let (mut full, mut actual) = (backdrop.clone(), backdrop.clone());
                r.composite_iso_with(&ctx, &layer, body.clone(), &mut full, ctx.opacity(&layer) as f32, Some(mask.clone()));
                r.draw_layer(&ctx, &layer, &mut actual, false);
                assert!(actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?} {mode:?} at {time}");
            }
        }
    }
}

#[test]
fn matte_rounding_tracks_the_blend_including_the_inverted_exterior() {
    use crate::color::Region;
    use effectcraft_project::BitDepth;

    for (depth, masked) in [(BitDepth::Bpc8, false), (BitDepth::Bpc16, false), (BitDepth::Bpc8, true), (BitDepth::Bpc16, true)] {
        let (mut p, cid, comp) = setup();
        p.settings.bit_depth = depth;
        let (w, h) = if masked { (200, 100) } else { (17, 13) };
        let mut matte = solid(&mut p, &comp, [0.31, 0.18, 0.87], w, h);
        matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(61.0);
        if masked {
            let path = ShapePath::rect([29.25, 54.75], 17.0, 13.0);
            let mask = build::mask(&mut Ids(&mut p.next_id), "Mask", path, MaskMode::Add, [255, 0, 0]);
            matte.props.sub_mut("masks").unwrap().children.push(mask.into());
        } else {
            matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([37.5, 60.5, 0.0]);
        }
        let mut fill = solid(&mut p, &comp, [0.72, 0.43, 0.54], 200, 100);
        fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(79.0);
        let id = matte.id;
        p.comp_mut(cid).unwrap().layers.extend([matte, fill]);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let provider = &ctx.comp.layers[0];
        let mut mask = crate::Image::new(200, 100);
        let buf = r.layer_buf(&ctx, provider).unwrap();
        r.place(&ctx, provider, &buf, &mut mask, BlendMode::Normal, ctx.opacity(provider) as f32);
        let mut layer = ctx.comp.layers[1].clone();
        let mut body = crate::Image::new(200, 100);
        let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
        r.place(&ctx, &layer, &st.body, &mut body, BlendMode::Normal, 1.0);
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: id, kind });
            let mut image = crate::Image::new(200, 100);
            let changed = r.draw_layer(&ctx, &layer, &mut image, true);
            let mut full = crate::Image::new(200, 100);
            r.composite_iso_with(&ctx, &layer, body.clone(), &mut full, ctx.opacity(&layer) as f32, Some(mask.clone()));
            assert_eq!(image.data, full.data, "{depth:?} {kind:?} masked {masked}");
            r.pipe.quantize(&mut full);
            assert_ne!(image.data, full.data, "{depth:?} {kind:?} must exercise rounding");
            if matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
                let Region::Rect(rect) = changed else { panic!("expected a compact blend for {kind:?}") };
                assert!((rect.x1 - rect.x0) * (rect.y1 - rect.y0) < image.width * image.height / 4);
            }
            r.pipe.quantize_region(&mut image, changed, None);
            assert_eq!(image.data, full.data, "{depth:?} {kind:?} {changed:?}");
        }
    }
}

#[test]
fn a_canvas_sized_matte_crossing_a_small_fill_matches_full_placement() {
    for opacity in [0.0, 58.0, 100.0] {
        let (mut p, cid, comp) = setup();
        let mut matte = solid(&mut p, &comp, [0.63, 0.22, 0.08], 200, 100);
        matte.switches.video = false;
        matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([114.0, 50.0, 0.0]);
        let mut fill = solid(&mut p, &comp, [0.41, 0.33, 0.19], 21, 19);
        fill.props.prop_mut("transform/position").unwrap().value = Value::Vec3([14.5, 47.5, 0.0]);
        fill.preserve_transparency = true;
        fill.blend_mode = BlendMode::Screen;
        p.comp_mut(cid).unwrap().layers.extend([matte, fill]);
        for clip in [None, Some(crate::color::PxRect { x0: 9, y0: 42, x1: 190, y1: 94 })] {
            let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            r.clip = clip;
            let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
            let provider = &ctx.comp.layers[0];
            let buf = r.layer_buf(&ctx, provider).unwrap();
            let mut mask = crate::Image::new(200, 100);
            r.place(&ctx, provider, &buf, &mut mask, BlendMode::Normal, ctx.opacity(provider) as f32);
            let mut layer = ctx.comp.layers[1].clone();
            let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
            let mut body = crate::Image::new(200, 100);
            r.place(&ctx, &layer, &st.body, &mut body, BlendMode::Normal, 1.0);
            for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
                layer.track_matte = Some(TrackMatte { layer: provider.id, kind });
                let mut actual = crate::Image::filled(200, 100, [0.1, 0.08, 0.14, 0.51]);
                let mut full = actual.clone();
                r.composite_iso_with(&ctx, &layer, body.clone(), &mut full, 1.0, Some(mask.clone()));
                r.draw_layer(&ctx, &layer, &mut actual, false);
                assert!(
                    actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)),
                    "{kind:?}, opacity {opacity}, clip {clip:?}"
                );
            }
        }
    }
}

/// Only what an adjustment layer covers, and what its blur reads around that, is worked out.
#[test]
fn a_small_adjustment_layer_matches_adjusting_the_whole_canvas() {
    let (mut p, cid, comp) = setup();
    let end = Tick::from_seconds_f64(1.0);
    let mut matte = solid(&mut p, &comp, [0.1, 0.8, 0.6], 26, 13);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([70.0, 40.0, 0.0]);
    let mut small = solid(&mut p, &comp, [1.0; 3], 31, 19);
    small.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 20.0, 0.0])), Keyframe::new(end, Value::Vec3([110.0, 50.5, 0.0]))];
    small.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.0);
    let mut masked = solid(&mut p, &comp, [1.0; 3], 200, 100);
    let mask = build::mask(&mut Ids(&mut p.next_id), "Mask", ShapePath::rect([4.0, 60.0], 24.0, 32.0), MaskMode::Add, [255, 0, 0]);
    masked.props.sub_mut("masks").unwrap().children.push(mask.into());
    let matte_id = matte.id;
    let blur = |v| ("ec.blur.gaussian", vec![("blurriness", Value::Scalar(v))]);
    // The sampled kernel is exact. A running sum rounds differently from another start.
    let stacks = [
        (vec![], 0.0),
        (vec![("ec.channel.invert", vec![])], 0.0),
        // The crop follows the matte, but the noise field must stay on the canvas.
        (vec![("ec.noise.addgrain", vec![])], 0.0),
        (vec![("ec.channel.invert", vec![]), ("ec.noise.addgrain", vec![("preset", Value::Enum(2))])], 0.0),
        (
            vec![
                ("ec.noise.noise", vec![("amount", Value::Scalar(33.0))]),
                ("ec.noise.noisealpha", vec![("amount", Value::Scalar(27.0)), ("noise", Value::Enum(2))]),
                ("ec.noise.noisehlsauto", vec![("lightness", Value::Scalar(39.0)), ("noise", Value::Enum(2))]),
            ],
            0.0,
        ),
        (
            vec![
                ("ec.blur.directional", vec![("direction", Value::Scalar(33.75)), ("length", Value::Scalar(7.5))]),
                ("ec.noise.addgrain", vec![]),
                ("ec.blur.directional", vec![("direction", Value::Scalar(-68.0)), ("length", Value::Scalar(4.25))]),
            ],
            0.0,
        ),
        (vec![("ec.blur.directional", vec![("direction", Value::Scalar(-48.5)), ("length", Value::Scalar(31.5))])], 0.0),
        (vec![("ec.blur.gaussian", vec![("blurriness", Value::Scalar(4.0)), ("dimensions", Value::Enum(2))])], 0.0),
        (vec![("ec.blur.fastbox", vec![("radius", Value::Scalar(1.75)), ("dimensions", Value::Enum(1))])], 1e-5),
        (vec![blur(4.0), ("ec.channel.invert", vec![]), blur(5.0)], 0.0),
        (vec![blur(14.0), ("ec.blur.fastbox", vec![("radius", Value::Scalar(2.5)), ("iterations", Value::Scalar(3.0))])], 1e-5),
        (
            vec![
                ("ec.blur.gaussian", vec![("blurriness", Value::Scalar(4.5)), ("dimensions", Value::Enum(1))]),
                ("ec.blur.fastbox", vec![("radius", Value::Scalar(1.25)), ("iterations", Value::Scalar(3.0)), ("dimensions", Value::Enum(2))]),
            ],
            1e-5,
        ),
        (vec![("ec.blur.directional", vec![("length", Value::Scalar(27.5)), ("direction", Value::Scalar(63.0))]), blur(3.0)], 1e-5),
    ];
    let mut layers = Vec::new();
    let mut spinning = small.clone();
    spinning.props.prop_mut("transform/rotation").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(-240.0)), Keyframe::new(end, Value::Scalar(310.0))];
    spinning.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([160.0, 65.0, 100.0]);
    for (stack, tolerance) in &stacks {
        for base in [&small, &masked, &spinning] {
            let mut layer = base.clone();
            layer.switches.adjustment = true;
            if stack.iter().any(|(id, _)| *id == "ec.blur.directional") {
                layer.props.prop_mut("transform/rotation").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, Value::Scalar(-21.0)), Keyframe::new(end, Value::Scalar(94.0))];
            }
            for (id, params) in stack {
                add_effect_200(&mut p, &mut layer, id, params);
            }
            layers.push((layer, *tolerance));
        }
    }
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.push(matte);
    c.layers.extend(layers.iter().map(|(l, _)| l.clone()));
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
    let mut backdrop = crate::Image::new(200, 100);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        let v = (i * 37 % 200) as f32 / 200.0;
        *px = [v * 0.5, v * 0.25, 0.1 * v, v];
    }
    for (n, (layer, tolerance)) in layers.iter_mut().enumerate() {
        let adjusted = r.apply_effects(&ctx, layer, crate::Buf { img: backdrop.clone(), offset: [0.0; 2], scale: 1.0 }, true).img;
        for (shutter, kind) in [(false, None), (true, None), (false, Some(MatteKind::Alpha)), (true, Some(MatteKind::LumaInverted))] {
            layer.switches.motion_blur = shutter;
            layer.track_matte = kind.map(|kind| TrackMatte { layer: matte_id, kind });
            layer.blend_mode = BlendMode::Normal;
            let mut foot = r.layer_source(&ctx, layer).unwrap();
            let _ = crate::masks::apply(&ctx, layer, &mut foot, r.mask_blur(&ctx, layer));
            let (mut placed, mut coverage) = (crate::Image::new(200, 100), crate::Image::new(200, 100));
            r.place(&ctx, layer, &foot, &mut placed, BlendMode::Normal, 1.0);
            r.composite_iso(&ctx, layer, placed, &mut coverage, 1.0);
            for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve, BlendMode::StencilAlpha] {
                layer.blend_mode = mode;
                let opacity = ctx.opacity(layer) as f32;
                let (mut actual, mut full) = (backdrop.clone(), backdrop.clone());
                if mode == BlendMode::Normal {
                    for ((c, a), m) in full.data.iter_mut().zip(&adjusted.data).zip(&coverage.data) {
                        for i in 0..4 {
                            c[i] += (a[i] - c[i]) * (m[3] * opacity);
                        }
                    }
                } else {
                    let mut iso = adjusted.clone();
                    iso.data.iter_mut().zip(&coverage.data).for_each(|(p, m)| *p = p.map(|v| v * m[3]));
                    full.blend_from(&iso, mode, opacity, layer.id.0 as u32);
                }
                r.draw_layer(&ctx, layer, &mut actual, false);
                let worst = actual.data.iter().flatten().zip(full.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(worst <= *tolerance, "layer {n}, shutter {shutter}, matte {kind:?}, {mode:?}: {worst}");
            }
        }
    }
}

#[test]
fn a_moving_layer_keeps_the_backdrop_in_its_export_window() {
    use crate::canvas::Canvas;
    use crate::color::PxRect;

    let (mut p, id, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut layer = solid(&mut p, &comp, [0.7, 0.1, 0.4], 43, 27);
    layer.switches.motion_blur = true;
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([27.5, 21.5, 0.0])), Keyframe::new(comp.frame_rate.tick_of(2), Value::Vec3([87.5, 31.5, 0.0]))];
    let rect = PxRect { x0: 41, y0: 23, x1: 74, y1: 40 };
    let ctx = EvalCtx::new(&p, id, &comp, comp.frame_rate.tick_of(1));
    let mut renderer = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    renderer.clip = Some(rect);
    let mut canvas = Canvas::clipped(comp.width, comp.height, rect);
    renderer.draw_layer_reusing(&ctx, &layer, &mut canvas, true, &mut None);
    let (_, img) = canvas.window_image(Some(rect)).expect("shutter expanded to the whole canvas");
    assert!(img.data.len() * 10 < (comp.width * comp.height) as usize);
    assert!(img.data.iter().any(|p| p[3] > 0.0));

    // A single pose cannot use the deferred affine queue for stencil modes.
    // The settled layer must still consume only the retained backdrop.
    let before = img.clone();
    layer.switches.motion_blur = false;
    layer.blend_mode = effectcraft_color::BlendMode::StencilLuma;
    layer.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(23.0);
    renderer.draw_layer_reusing(&ctx, &layer, &mut canvas, false, &mut None);
    let (_, img) = canvas.window_image(Some(rect)).expect("settled stencil expanded the canvas");
    assert_eq!(img.data.len(), before.data.len());
    assert!(img.data.iter().any(|p| p[3] > 0.0));
    assert!(img.data.iter().zip(&before.data).any(|(after, before)| after[3] < before[3]));
}

#[test]
fn an_integral_solid_builds_only_its_visible_source_and_fractional_edges_keep_the_filter() {
    use crate::color::PxRect;
    use crate::pipeline::MASKED_SOURCE_BUILDS;
    use effectcraft_project::BitDepth;

    let (mut p, cid, comp) = setup();
    p.settings.working_space = None;
    p.settings.blend_linear = false;
    let mut layer = solid(&mut p, &comp, [0.7, 0.19, 0.48], 200, 100);
    layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(61.0);
    layer.switches.motion_blur = false;
    p.comp_mut(cid).unwrap().layers.push(layer);
    let r = PxRect { x0: 41, y0: 23, x1: 74, y1: 40 };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        p.settings.bit_depth = depth;
        for (x, y, full_source) in [(100.0, 50.0, false), (156.0, 81.0, false), (-40.0, -18.0, false), (190.0, 50.0, false), (156.25, 81.5, true)] {
            let layer = &mut p.comp_mut(cid).unwrap().layers[0];
            layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
            let mut renderer = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let reference = renderer.comp_frame_cpu(cid, Tick::ZERO).crop(41, 23, 33, 17);
            renderer.job = Some(1);
            assert!(renderer.clip_output(cid, r));
            MASKED_SOURCE_BUILDS.set(0);
            let crop = renderer.comp_frame_cpu(cid, Tick::ZERO);
            assert_eq!(MASKED_SOURCE_BUILDS.get() != 0, full_source, "{depth:?} {x} {y}");
            assert!(crop == reference, "{depth:?} {x} {y}");
        }
    }
}

/// A precomp's transparent margins are left out before its effects, motion blur and matte.
#[test]
fn a_mostly_empty_precomp_draws_the_same_without_its_margins() {
    let (mut p, cid, comp) = setup();
    let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    for (x, y) in [(110.0, 45.0), (131.5, 38.25)] {
        let mut dot = solid(&mut p, &comp, [0.9, 0.6, 0.2], 13, 9);
        dot.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
        inner.layers.push(dot);
    }
    let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let end = Tick::from_seconds_f64(1.0);
    let base = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (200, 100), None);
    let mut layers = vec![];
    for (scale, blurriness, shutter) in [(100.0, 6.0, false), (100.0, 0.0, true), (30.0, 9.0, true), (170.0, 20.0, false)] {
        let mut l = base.clone();
        l.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([scale, scale, 100.0]);
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([60.0, 40.0, 0.0])), Keyframe::new(end, Value::Vec3([131.0, 62.0, 0.0]))];
        l.switches.motion_blur = shutter;
        if blurriness > 0.0 {
            add_effect_200(&mut p, &mut l, "ec.blur.gaussian", &[("blurriness", Value::Scalar(blurriness))]);
        }
        layers.push(l);
    }
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend(layers);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
    for (n, layer) in ctx.comp.layers.iter().enumerate() {
        let full = r.apply_effects(&ctx, layer, r.masked_source(&ctx, layer).unwrap(), false);
        let trimmed = r.content_buf(&ctx, layer).unwrap();
        assert!(trimmed.img.data.len() < full.img.data.len(), "layer {n}");
        let mut expected = crate::Image::filled(200, 100, [0.1, 0.2, 0.3, 1.0]);
        let mut actual = expected.clone();
        let blank = expected.clone();
        r.place(&ctx, layer, &full, &mut expected, BlendMode::Normal, 1.0);
        r.draw_layer(&ctx, layer, &mut actual, false);
        assert_ne!(expected.data, blank.data);
        let worst = actual.data.iter().flatten().zip(expected.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst <= 1e-4, "layer {n}: {worst}");
    }
}

#[test]
fn a_trimmed_rotating_precomp_keeps_the_untrimmed_shutter_grid_and_blur_reach() {
    let (mut p, cid, comp) = setup();
    let end = Tick::from_seconds_f64(1.0);
    let mut inner = Comp::new(513, 257, FrameRate::FPS_30, end);
    let mut dot = solid(&mut p, &inner, [0.3, 0.6, 0.9], 17, 13);
    dot.props.prop_mut("transform/position").unwrap().value = Value::Vec3([279.0, 146.0, 0.0]);
    inner.layers.push(dot);
    let item = p.add_item("Spinning", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut layer = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (513, 257), None);
    layer.switches.motion_blur = true;
    layer.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(360.0))];
    layer.props.prop_mut("transform/scale").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([68.0, 90.0, 100.0])), Keyframe::new(end, Value::Vec3([153.0, 115.0, 100.0]))];
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.motion_blur_samples = 2;
    for pass in 0..3 {
        if pass == 1 {
            add_effect_200(&mut p, &mut layer, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0)), ("repeatEdge", Value::Bool(false))]);
        } else if pass == 2 {
            let params = [("radius", Value::Scalar(3.5)), ("iterations", Value::Scalar(3.0)), ("repeatEdge", Value::Bool(false))];
            add_effect_200(&mut p, &mut layer, "ec.blur.fastbox", &params);
        }
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
        let full = r.apply_effects(&ctx, &layer, r.masked_source(&ctx, &layer).unwrap(), false);
        let trimmed = r.content_buf(&ctx, &layer).unwrap();
        assert!(trimmed.img.data.len() < full.img.data.len());
        let expected = r.placement(&ctx, &layer, &full);
        assert!(expected.matrices.len() > ctx.comp.motion_blur_samples as usize);
        assert_eq!(r.placement(&ctx, &layer, &trimmed).matrices.len(), expected.matrices.len());
        let mut reference = crate::Image::new(200, 100);
        r.place(&ctx, &layer, &full, &mut reference, BlendMode::Normal, 1.0);
        assert!(reference.alpha_bounds().is_some());
        let mut actual = crate::Image::new(200, 100);
        r.draw_layer(&ctx, &layer, &mut actual, true);
        let worst = actual.data.iter().flatten().zip(reference.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst <= 1e-4, "pass {pass}: {worst}");
    }
    // A pointwise stack trimmed by rect-culling keeps the untrimmed shutter grid:
    // the cropped window alone would travel less and pick fewer samples.
    add_effect_200(&mut p, &mut layer, "ec.color.exposure", &[]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
    let full = r.apply_effects(&ctx, &layer, r.masked_source(&ctx, &layer).unwrap(), false);
    let mut trimmed = full.clone();
    trimmed.trim();
    assert!(trimmed.img.data.len() < full.img.data.len());
    assert_eq!(r.placement(&ctx, &layer, &trimmed).matrices.len(), r.placement(&ctx, &layer, &full).matrices.len());
}

/// Echo keeps a precomp's picture for each time it reads, without the margins too.
#[test]
fn echoes_of_a_mostly_empty_precomp_match_and_take_less_memory() {
    use crate::memory::MemoryHolder;
    let (mut p, cid, comp) = setup();
    let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut dot = solid(&mut p, &comp, [0.9, 0.6, 0.2], 13, 9);
    dot.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 20.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([140.0, 70.5, 0.0]))];
    inner.layers.push(dot);
    let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let draw = |p: &mut Project, whole: bool| {
        let mut l = build::layer(p, &comp, "Pre", LayerSource::Comp { item }, (200, 100), None);
        add_effect_200(p, &mut l, "ec.blur.gaussian", &[("blurriness", Value::Scalar(3.0))]);
        add_effect_200(p, &mut l, "ec.time.echo", &[("numberOfEchoes", Value::Scalar(3.0)), ("echoTime", Value::Scalar(-0.1))]);
        if whole {
            // (it could paint anywhere, so the layer's rectangle is kept)
            add_effect_200(p, &mut l, "ec.color.brightnesscontrast", &[]);
        }
        let c = p.comp_mut(cid).unwrap();
        c.layers = Default::default();
        c.layers.push(l);
        let cache = crate::LayerCache::default();
        let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
        r.cache = Some(&cache);
        r.job = Some(1);
        let img = r.comp_frame(cid, Tick::from_seconds_f64(0.5));
        (img, cache.bytes())
    };
    let ((expected, all), (actual, some)) = (draw(&mut p, true), draw(&mut p, false));
    assert!(expected.data.iter().any(|c| c[3] > 0.1));
    let worst = actual.data.iter().flatten().zip(expected.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst <= 1e-4, "{worst}");
    assert!(some < all, "{some} of {all} bytes");
}

#[test]
fn odd_rotated_landings_cover_every_drawn_pixel_without_filling_offscreen_shutter_gaps() {
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::{Sampling, WarpOpts, composite_warp};

    let buf = crate::Buf { img: crate::Image::filled(17, 9, [0.7; 4]), offset: [0.0; 2], scale: 1.0 };
    let (w, h) = (103, 57);
    let bounds = |matrices| {
        let at = crate::Placement { matrices, sampling: Sampling::Bicubic, seed: 0 };
        crate::layers::land_rect(&at, &buf, w, h)
    };
    // Both rectangles are outside positive edges, but their union crosses the canvas.
    let right = Mat3::translate(vec2(130.0, 2.0));
    let below = Mat3::translate(vec2(2.0, 90.0));
    let empty = bounds(vec![right, below]);
    assert!(empty.x0 == empty.x1 || empty.y0 == empty.y1);
    for (angle, x, y) in [(31.5, 5.25, 11.5), (-89.75, 101.5, 54.25), (151.0, 38.75, 33.5)] {
        let m = Mat3::layer_2d(vec2(8.5, 4.5), vec2(x, y), vec2(-193.0, 71.0), angle);
        let r = bounds(vec![right, m, below]);
        assert_eq!(r, bounds(vec![m]));
        let mut drawn = crate::Image::new(w, h);
        composite_warp(&mut drawn, &buf.img, &m, &WarpOpts { sampling: Sampling::Bicubic, ..Default::default() });
        assert!(drawn.data.iter().any(|p| p[3] > 0.0));
        for (i, p) in drawn.data.iter().enumerate().filter(|(_, p)| p[3] != 0.0) {
            let (x, y) = (i as u32 % w, i as u32 / w);
            assert!(r.x0 <= x && x < r.x1 && r.y0 <= y && y < r.y1, "{p:?} at {x},{y} outside {r:?}");
        }
    }

    // All four projected corners can be finite even when the horizon crosses the source.
    let horizon = Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-0.125, 0.0, 1.0]]);
    let overflow = Mat3::scale(vec2(f64::MAX, 1.0));
    for m in [horizon, overflow, Mat3::translate(vec2(f64::NAN, 1.0))] {
        assert_eq!(bounds(vec![m]), crate::color::PxRect { x0: 0, y0: 0, x1: w, y1: h });
    }
}

#[test]
fn a_rotating_matte_clipped_to_an_odd_card_matches_a_full_canvas() {
    let (mut p, cid, mut comp) = setup();
    let (w, h) = (201, 101);
    (comp.width, comp.height) = (w, h);
    let mut matte = solid(&mut p, &comp, [0.2, 0.91, 0.6], 55, 27);
    matte.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([-380.0, 380.0, 100.0]);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.5, 0.0]);
    matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(79.0);
    matte.props.prop_mut("transform/rotation").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(-90.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(150.0))];
    matte.switches.motion_blur = true;
    let mut card = solid(&mut p, &comp, [0.93, 0.24, 0.72], 19, 13);
    card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([76.25, 94.5, 0.0]);
    card.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(17.0);
    comp.enable_motion_blur = true;
    comp.layers.extend([matte, card]);
    *p.comp_mut(cid).unwrap() = comp;
    let mut backdrop = crate::Image::new(w, h);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        let a = (i % 1024) as f32 / 1023.0;
        *px = [a * 0.3, a * 0.5, a * 0.7, a];
    }
    for motion_blur in [false, true] {
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
        let m = &ctx.comp.layers[0];
        let buf = r.layer_buf(&ctx, m).unwrap();
        let pl = r.placement(&ctx, m, &buf);
        assert_eq!(pl.matrices.len() > 1, motion_blur);
        let area = crate::color::PxRect { x0: 63, y0: 83, x1: 90, y1: h };
        let window = |buf: &crate::Buf| crate::layers::matte_window((w, h), area, &pl, buf, 0.79);
        assert_eq!(window(&buf), Some(area));
        let mut unsafe_matte = (*buf).clone();
        for v in [f32::NAN, f32::INFINITY, f32::MAX] {
            unsafe_matte.img.data[0][0] = v;
            assert!(window(&unsafe_matte).is_none());
        }
        let mut layer = ctx.comp.layers[1].clone();
        for kind in [MatteKind::Alpha, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: m.id, kind });
            for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
                layer.blend_mode = mode;
                let mut actual = backdrop.clone();
                let mut full = backdrop.clone();
                let mut iso = crate::Image::new(w, h);
                let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
                r.place(&ctx, &layer, &st.body, &mut iso, BlendMode::Normal, 1.0);
                r.composite_iso(&ctx, &layer, iso, &mut full, ctx.opacity(&layer) as f32);
                r.draw_layer(&ctx, &layer, &mut actual, false);
                assert_ne!(full.data, backdrop.data);
                assert!(
                    actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)),
                    "{mode:?}, {kind:?}, shutter {motion_blur}"
                );
            }
        }
    }
}

/// The source covers the canvas throughout the shutter. Only a positive
/// matte can limit the fill, and the output must match independent full
/// placements even for a hidden, partially offscreen provider.
#[test]
fn small_matte_limits_a_large_fill_only_for_positive_modes() {
    let (mut p, cid, comp) = setup();
    let moving = |x: f64, y: f64| {
        vec![
            Keyframe::new(Tick::ZERO, Value::Vec3([x - 24.0, y - 7.0, 0.0])),
            Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([x + 24.0, y + 7.0, 0.0])),
        ]
    };
    let mut provider = solid(&mut p, &comp, [0.15, 0.71, 0.34], 19, 13);
    provider.switches.video = false;
    provider.switches.motion_blur = true;
    provider.props.prop_mut("transform/position").unwrap().keys = moving(195.25, 35.75);
    provider.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(67.0);
    provider.out_point = Tick::from_seconds_f64(0.75);
    let mut fill = solid(&mut p, &comp, [0.81, 0.17, 0.48], 280, 160);
    fill.props.prop_mut("transform/position").unwrap().keys = moving(100.5, 50.25);
    fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(79.0);
    let provider_id = provider.id;
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([provider, fill]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let backdrop = crate::Image::filled(200, 100, [0.13, 0.25, 0.09, 0.61]);
    for (time, blur) in [(0.5, false), (0.5, true), (1.0, true)] {
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(time));
        let mut layer = ctx.comp.layers[1].clone();
        layer.switches.motion_blur = blur;
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: provider_id, kind });
            let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
            for (mode, preserve) in [(BlendMode::Normal, false), (BlendMode::Screen, true), (BlendMode::Dissolve, false), (BlendMode::StencilLuma, false)] {
                layer.blend_mode = mode;
                layer.preserve_transparency = preserve;
                let mut iso = crate::Image::new(200, 100);
                let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
                r.place(&ctx, &layer, &st.body, &mut iso, BlendMode::Normal, 1.0);
                let (mut actual, mut full) = (backdrop.clone(), backdrop.clone());
                r.composite_iso(&ctx, &layer, iso, &mut full, ctx.opacity(&layer) as f32);
                let region = r.draw_layer(&ctx, &layer, &mut actual, false);
                assert!(
                    actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)),
                    "{kind:?} {mode:?} at {time}, blur {blur}"
                );
                if mode == BlendMode::Normal {
                    assert_eq!(actual.get(20, 50) != backdrop.get(20, 50), inverted);
                    if !inverted && time == 0.5 {
                        assert_ne!(actual.get(195, 36), backdrop.get(195, 36));
                        assert!(matches!(region, crate::color::Region::Rect(r) if r.x0 > 100 && r.y1 < 80));
                    } else if !inverted {
                        assert_eq!(region, crate::color::Region::Empty);
                    }
                }
            }
        }
    }
}

#[test]
fn exceptional_matte_damage_follows_the_selected_channels() {
    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [f32::NAN, 0.5, 0.2], 12, 8);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([64.0, 44.0, 0.0]);
    let mut card = solid(&mut p, &comp, [0.2, 0.4, 0.7], 10, 10);
    card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([30.0, 30.0, 0.0]);
    p.comp_mut(cid).unwrap().layers.extend([matte, card]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let provider = &ctx.comp.layers[0];
    let mut layer = ctx.comp.layers[1].clone();
    for kind in [MatteKind::Alpha, MatteKind::AlphaInverted, MatteKind::Luma, MatteKind::LumaInverted] {
        layer.track_matte = Some(TrackMatte { layer: provider.id, kind });
        let mut image = crate::Image::new(200, 100);
        let crate::color::Region::Rect(rect) = r.draw_layer(&ctx, &layer, &mut image, false) else {
            panic!("expected bounded damage for {kind:?}");
        };
        let luma = matches!(kind, MatteKind::Luma | MatteKind::LumaInverted);
        assert_eq!(image.get(64, 44)[3].is_nan(), luma, "{kind:?}");
        assert_eq!((rect.x0..rect.x1).contains(&64) && (rect.y0..rect.y1).contains(&44), luma, "{kind:?}");
        assert!(rect.x0 > 0 && rect.y0 > 0 && rect.x1 < 100 && rect.y1 < 75, "{kind:?} {rect:?}");
        assert_eq!(image.get(30, 30)[3] > 0.0, matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted));
    }
}

/// A half-frame shutter already fits in an isolated image. Its positive
/// matte should still limit both the shutter and the final rounding pass.
#[test]
fn an_isolatable_shutter_uses_the_smaller_positive_matte() {
    use crate::color::Region;

    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [0.19, 0.61, 0.37], 13, 9);
    matte.switches.video = false;
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([34.75, 43.25, 0.0]);
    matte.out_point = Tick::from_seconds_f64(0.75);
    let mut card = solid(&mut p, &comp, [0.36, 0.25, 0.78], 131, 69);
    card.switches.motion_blur = true;
    card.blend_mode = BlendMode::Screen;
    card.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([25.5, 45.25, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([174.5, 55.25, 0.0]))];
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([matte, card]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    for time in [0.5, 0.8] {
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(time));
        let provider = &ctx.comp.layers[0];
        let mut mask = crate::Image::new(200, 100);
        if provider.is_active_at(ctx.time) {
            let buf = r.layer_buf(&ctx, provider).unwrap();
            r.place(&ctx, provider, &buf, &mut mask, BlendMode::Normal, 1.0);
        }
        let mut layer = ctx.comp.layers[1].clone();
        let st = r.styled_to_blend(r.styled(&ctx, &layer, None).unwrap());
        assert!(r.placement(&ctx, &layer, &st.body).matrices.len() > 1);
        let mut body = crate::Image::new(200, 100);
        r.place(&ctx, &layer, &st.body, &mut body, BlendMode::Normal, 1.0);
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: provider.id, kind });
            let mut actual = crate::Image::filled(200, 100, [0.12, 0.08, 0.21, 0.55]);
            let mut full = actual.clone();
            r.composite_iso_with(&ctx, &layer, body.clone(), &mut full, 1.0, Some(mask.clone()));
            let region = r.draw_layer(&ctx, &layer, &mut actual, false);
            assert!(actual.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?} at {time}");
            if matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
                if provider.is_active_at(ctx.time) {
                    assert!(matches!(region, Region::Rect(r) if r.x1 < 60 && r.y1 < 60));
                } else {
                    assert_eq!(region, Region::Empty);
                }
            } else {
                assert!(matches!(region, Region::Rect(r) if r.x1 > 150));
            }
        }
    }
}

/// An odd damage tile cuts through the trajectory. Some samples miss the
/// tile completely. Both direct and isolated draws must preserve their weight.
#[test]
fn clipped_shutters_keep_the_full_sampling_grid_and_leave_the_rest_untouched() {
    let (p, cid) = held::scene(|_, comp, layer| {
        comp.enable_motion_blur = true;
        layer.switches.motion_blur = true;
        layer.blend_mode = BlendMode::Screen;
        held::position(layer, &[(Tick::ZERO, 10.25), (FrameRate::FPS_30.tick_of(2), 190.75)]);
    });
    let full = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let tile = crate::color::PxRect { x0: 113, y0: 37, x1: 129, y1: 58 };
    let clipped = Renderer { clip: Some(tile), ..full };
    let ctx = full.ctx(cid, p.comp(cid).unwrap(), FrameRate::FPS_30.tick_of(1));
    let mut layer = ctx.comp.layers[0].clone();
    let buf = full.layer_source(&ctx, &layer).unwrap();
    assert!(full.placement(&ctx, &layer, &buf).matrices.len() > 1);
    let background = crate::Image::filled(200, 100, [0.1, 0.2, 0.3, 0.55]);
    for preserve in [false, true] {
        layer.preserve_transparency = preserve;
        let mut expected = background.clone();
        let mut actual = background.clone();
        full.draw_layer(&ctx, &layer, &mut expected, false);
        clipped.draw_layer(&ctx, &layer, &mut actual, false);
        assert_ne!(actual, background);
        for (i, pixel) in actual.data.iter().enumerate() {
            let (x, y) = (i as u32 % actual.width, i as u32 / actual.width);
            let inside = (tile.x0..tile.x1).contains(&x) && (tile.y0..tile.y1).contains(&y);
            let want = if inside { expected.data[i] } else { background.data[i] };
            assert_eq!(pixel.map(f32::to_bits), want.map(f32::to_bits), "{x},{y} preserve={preserve}");
        }
    }
}

#[test]
fn white_adjustment_coverage_matches_full_placement_on_both_sides_of_an_integer_shift() {
    let (mut p, cid, comp) = setup();
    let mut provider = solid(&mut p, &comp, [0.9, 0.3, 0.6], 15, 11);
    provider.switches.video = false;
    provider.props.prop_mut("transform/position").unwrap().value = Value::Vec3([3.75, 61.5, 0.0]);
    provider.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(59.0);
    let provider_id = provider.id;
    let mut grade = solid(&mut p, &comp, [0.0; 3], 200, 100);
    grade.switches.adjustment = true;
    p.comp_mut(cid).unwrap().layers.extend([provider, grade]);
    let r = Renderer::new(&p, &NoFootage, Default::default());
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let mut layer = ctx.comp.layers[1].clone();
    let backdrop = crate::Image::filled(200, 100, [0.12, 0.15, 0.27, 0.37]);
    for x in [100.0, 100.25, 104.0] {
        layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: provider_id, kind });
            layer.blend_mode = BlendMode::Normal;
            let foot = r.layer_source(&ctx, &layer).unwrap();
            let mut placed = crate::Image::new(200, 100);
            r.place(&ctx, &layer, &foot, &mut placed, BlendMode::Normal, 1.0);
            let mut coverage = crate::Image::new(200, 100);
            r.composite_iso(&ctx, &layer, placed, &mut coverage, 1.0);
            let mut top = backdrop.clone();
            top.data.iter_mut().zip(&coverage.data).for_each(|(p, m)| *p = p.map(|v| v * m[3]));
            let mut expected = backdrop.clone();
            layer.blend_mode = BlendMode::Screen;
            expected.blend_from(&top, layer.blend_mode, 1.0, layer.id.0 as u32);
            let mut actual = backdrop.clone();
            crate::layers::WINDOW_MATRICES.set(0);
            r.draw_layer(&ctx, &layer, &mut actual, false);
            assert_eq!(crate::layers::WINDOW_MATRICES.get(), 2, "one placement each even after declining a translated solid");
            assert_ne!(expected, backdrop);
            assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?} at {x}");
        }
    }
}

/// Identical pixels inside the adjustment do not imply identical results.
/// The bright surround lies beyond both the solid and its placement fringe.
#[test]
fn spatial_adjustments_between_grades_still_see_the_distant_backdrop() {
    for (id, values) in [
        ("ec.blur.radial", vec![("type", Value::Enum(1)), ("amount", Value::Scalar(90.0)), ("center", Value::Vec2([0.0, 50.0]))]),
        ("ec.stylize.glow", vec![("radius", Value::Scalar(38.0))]),
        ("ec.distort.displacementmap", vec![("maxHorizontal", Value::Scalar(40.0)), ("maxVertical", Value::Scalar(0.0))]),
    ] {
        let (mut p, cid, comp) = setup();
        let mut layer = solid(&mut p, &comp, [1.0; 3], 4, 4);
        layer.switches.adjustment = true;
        layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.0, 50.0, 0.0]);
        add_effect_200(&mut p, &mut layer, "ec.color.exposure", &[]);
        add_effect_200(&mut p, &mut layer, id, &values);
        add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
        p.comp_mut(cid).unwrap().layers.push(layer);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let layer = &ctx.comp.layers[0];
        let center = |outside: f32| {
            let mut below = crate::Image::new(200, 100);
            for (i, px) in below.data.iter_mut().enumerate() {
                let v = if (92..108).contains(&(i % 200)) { 0.0 } else { outside };
                *px = [v, v, v, 1.0];
            }
            let whole = r.apply_effects(&ctx, layer, crate::Buf { img: below.clone(), offset: [0.0; 2], scale: 1.0 }, true);
            r.draw_layer(&ctx, layer, &mut below, false);
            assert_eq!(below.get(60, 50), [outside, outside, outside, 1.0], "{id} painted outside");
            let pixel = below.get(100, 50);
            assert_eq!(pixel, whole.img.get(100, 50), "{id} lost its input");
            pixel
        };
        assert_ne!(center(0.0), center(1.0), "{id} needs a nonlocal witness");
    }
}

/// The frame with every layer drawn: a profile lists them all.
fn every_layer_drawn(p: &Project, cid: ItemId, t: Tick) -> crate::Image {
    let profile = Default::default();
    let mut r = Renderer::new(p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    r.profile = Some(&profile);
    r.comp_frame_cpu(cid, t)
}

/// Whatever lies under a solid that hides the canvas is not drawn, and under one that does not, is.
#[test]
fn only_layers_that_nothing_shows_of_are_left_out_under_a_solid() {
    let (mut p, cid, comp) = setup();
    let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    inner.layers.push(solid(&mut p, &comp, [0.2, 0.9, 0.4], 90, 70));
    let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (200, 100), None);
    let mut soft = solid(&mut p, &comp, [0.9, 0.3, 0.1], 200, 100);
    add_effect_200(&mut p, &mut soft, "ec.blur.gaussian", &[("blurriness", Value::Scalar(9.0))]);
    let cover = solid(&mut p, &comp, [0.25, 0.5, 0.75], 200, 100);
    let mut above = solid(&mut p, &comp, [0.8, 0.6, 0.3], 60, 40);
    above.blend_mode = BlendMode::Multiply;
    let t = Tick::from_seconds_f64(0.5);
    let mut draw = |change: &dyn Fn(&mut effectcraft_project::Layer)| {
        let mut cover = cover.clone();
        change(&mut cover);
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers = Default::default();
        c.layers.extend([above.clone(), cover, pre.clone(), soft.clone()]);
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
        let hidden = r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100));
        assert_eq!(r.comp_frame_cpu(cid, t).data, every_layer_drawn(&p, cid, t).data);
        hidden
    };
    assert_eq!(draw(&|_| ()), 2);
    let set = |path: &'static str, v: Value| move |l: &mut effectcraft_project::Layer| l.props.prop_mut(path).unwrap().value = v.clone();
    assert_eq!(draw(&set("transform/opacity", Value::Scalar(99.0))), 0);
    assert_eq!(draw(&set("transform/position", Value::Vec3([101.0, 50.0, 0.0]))), 0);
    assert_eq!(draw(&set("transform/position", Value::Vec3([100.5, 50.0, 0.0]))), 0);
    assert_eq!(draw(&set("transform/rotation", Value::Scalar(3.0))), 0);
    assert_eq!(draw(&|l| l.blend_mode = BlendMode::Screen), 0);
    assert_eq!(draw(&|l| l.preserve_transparency = true), 0);
    let end = Tick::from_seconds_f64(1.0);
    let moving = vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0, 50.0, 0.0])), Keyframe::new(end, Value::Vec3([200.0, 50.0, 0.0]))];
    assert_eq!(
        draw(&|l| {
            l.props.prop_mut("transform/position").unwrap().keys = moving.clone();
            l.switches.motion_blur = true;
        }),
        0
    );
}

/// A layer outside the frame is left out only when its shadow, blur and motion stay outside too.
#[test]
fn a_layer_out_of_sight_is_left_out_unless_its_effects_or_motion_reach_the_frame() {
    let (mut p, cid, comp) = setup();
    let mut inner = Comp::new(40, 30, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    // Built against the outer comp, the solid would sit at its centre (100, 50),
    // wholly outside the 40x30 inner comp: centre it in the inner comp instead,
    // so the precomp actually has a picture for its blur to spread.
    let mut card = solid(&mut p, &comp, [0.2, 0.9, 0.4], 40, 30);
    card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([20.0, 15.0, 0.0]);
    inner.layers.push(card);
    let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (40, 30), None);
    add_effect(&mut p, &mut pre, "ec.blur.gaussian", [40.0, 30.0], &[("blurriness", Value::Scalar(20.0))]);
    let mut shape = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 100), None);
    let mut ids = Ids(&mut p.next_id);
    let rect = build::shape_rect(&mut ids, [40.0, 30.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
    shape.props.sub_mut("contents").unwrap().children.push(group.into());
    let shadow = [("distance", Value::Scalar(60.0)), ("softness", Value::Scalar(10.0)), ("direction", Value::Scalar(90.0))];
    add_effect_200(&mut p, &mut shape, "ec.perspective.dropshadow", &shadow);
    let mut fast = solid(&mut p, &comp, [0.9, 0.3, 0.1], 40, 30);
    fast.switches.motion_blur = true;
    let t = Tick::from_seconds_f64(0.5);
    let mut draw = |layer: &effectcraft_project::Layer, x: f64, by: f64| {
        let mut l = layer.clone();
        let pos = l.props.prop_mut("transform/position").unwrap();
        pos.value = Value::Vec3([x, 50.0, 0.0]);
        if by != 0.0 {
            pos.keys =
                vec![Keyframe::new(Tick::ZERO, Value::Vec3([x - by, 50.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([x + by, 50.0, 0.0]))];
        }
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers = Default::default();
        c.layers.push(l);
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
        let img = r.comp_frame_cpu(cid, t);
        assert_eq!(img.data, every_layer_drawn(&p, cid, t).data, "at {x}");
        (r.out_of_sight(&ctx, &ctx.comp.layers[0], (200, 100)), img.data.iter().any(|c| c[3] > 0.0))
    };
    for (layer, near, by) in [(&pre, -40.0, 0.0), (&shape, -45.0, 0.0), (&fast, -60.0, 3000.0)] {
        assert_eq!(draw(layer, -900.0, by), (true, false));
        assert_eq!(draw(layer, 1100.0, by), (true, false));
        // The layer itself is outside: only what is added around it shows.
        assert_eq!(draw(layer, near, by), (false, true));
    }
}

/// Exports always have an expression host. What is left out goes by whether an unseen comp or matte has
/// an expression, not by the host.
#[test]
fn an_expression_host_keeps_only_unseen_layers_that_could_use_it() {
    struct Same;
    impl crate::ExprHost for Same {
        fn eval(&self, _: &EvalCtx, _: &effectcraft_project::Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            Ok(value.clone())
        }
    }
    let expression = |l: &mut effectcraft_project::Layer| {
        let text = "value".into();
        l.props.prop_mut("transform/opacity").unwrap().expr = Some(effectcraft_project::Expression { text, enabled: true });
    };
    for (in_comp, in_matte) in [(false, false), (true, false), (false, true)] {
        let (mut p, cid, comp) = setup();
        let mut deepest = Comp::new(40, 30, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut card = solid(&mut p, &comp, [0.2, 0.9, 0.4], 40, 30);
        if in_comp {
            expression(&mut card);
        }
        deepest.layers.push(card);
        let item = p.add_item("Deepest", Label::Red, None, ItemKind::Comp(deepest.into()));
        let mut inner = Comp::new(40, 30, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        inner.layers.push(build::layer(&mut p, &comp, "Deepest", LayerSource::Comp { item }, (40, 30), None));
        let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
        let mut matte = solid(&mut p, &comp, [1.0; 3], 20, 20);
        matte.switches.video = false;
        if in_matte {
            expression(&mut matte);
        }
        let mut pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (40, 30), None);
        pre.track_matte = Some(effectcraft_project::TrackMatte { layer: matte.id, kind: effectcraft_project::MatteKind::Alpha });
        let mut far = pre.clone();
        far.id = effectcraft_project::LayerId(p.next_id);
        p.next_id += 1;
        far.props.prop_mut("transform/position").unwrap().value = Value::Vec3([-900.0, 50.0, 0.0]);
        let cover = solid(&mut p, &comp, [0.25, 0.5, 0.75], 200, 100);
        p.comp_mut(cid).unwrap().layers.extend([matte, far, cover, pre]);
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.expr = Some(&Same);
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let left_out = !in_comp && !in_matte;
        assert_eq!(r.covered_below(&ctx, &r.visible_layers(&ctx), (200, 100)), usize::from(left_out), "{in_comp} {in_matte}");
        assert_eq!(r.out_of_sight(&ctx, &ctx.comp.layers[1], (200, 100)), left_out, "{in_comp} {in_matte}");
        assert_eq!(r.comp_frame_cpu(cid, Tick::ZERO).data, every_layer_drawn(&p, cid, Tick::ZERO).data);
    }
}

/// A strict export fails on a movie it can't read, not on a still: only a comp with a movie, its own or a
/// proxy's, is drawn where nothing of it shows.
#[test]
fn a_strict_export_leaves_out_an_unseen_comp_of_stills_but_not_of_movies() {
    use effectcraft_project::{Footage, FootageKind, Proxy};
    for (kind, proxy, left_out) in [(FootageKind::Still, false, true), (FootageKind::Video, false, false), (FootageKind::Still, true, false)] {
        let (mut p, cid, comp) = setup();
        let clip = |path: &str, kind| Footage {
            path: path.into(),
            kind,
            has_video: true,
            width: 40,
            height: 30,
            duration: comp.duration,
            frame_rate: comp.frame_rate,
            ..Default::default()
        };
        let photo = p.add_item("Photo", Label::Aqua, None, ItemKind::Footage(clip("photo", kind)));
        let mut inner = Comp::new(40, 30, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        inner.layers.push(build::layer(&mut p, &comp, "Photo", LayerSource::Footage { item: photo }, (40, 30), None));
        let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
        if proxy {
            p.item_mut(photo).unwrap().proxy = Some(Box::new(Proxy { footage: clip("proxy.mp4", FootageKind::Video), enabled: true }));
        }
        let mut pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (40, 30), None);
        pre.props.prop_mut("transform/position").unwrap().value = Value::Vec3([-900.0, 50.0, 0.0]);
        p.comp_mut(cid).unwrap().layers.push(pre);
        let failure = Default::default();
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.vector_failure = Some(&failure);
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        assert_eq!(r.out_of_sight(&ctx, &ctx.comp.layers[0], (200, 100)), left_out, "{kind:?}, proxy: {proxy}");
        r.comp_frame_cpu(cid, Tick::ZERO);
        assert_eq!(failure.get().is_none(), left_out, "{kind:?}, proxy: {proxy}");
    }
}

#[test]
fn a_still_grade_joins_the_run_but_a_shutter_crossing_the_same_pose_needs_coverage() {
    use crate::canvas::Canvas;

    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = 0.0;
    let mut grade = solid(&mut p, &comp, [1.0; 3], 200, 100);
    grade.switches.adjustment = true;
    grade.switches.motion_blur = true;
    add_effect_200(&mut p, &mut grade, "ec.channel.invert", &[]);
    let mut moving = grade.clone();
    moving.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([100.0, 50.0, 0.0])), Keyframe::new(comp.frame_duration(), Value::Vec3([124.0, 50.0, 0.0]))];
    comp.layers.push(grade.clone());
    *p.comp_mut(cid).unwrap() = comp;
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let below = crate::Image::filled(200, 100, [0.2, 0.3, 0.4, 1.0]);
    let mut canvas = Canvas::of(below.clone());
    assert_eq!(r.draw_adjustment_run(&ctx, &[&grade, &moving], &mut canvas), 1);
    let mut expected = below.clone();
    grade.switches.motion_blur = false;
    r.draw_layer(&ctx, &grade, &mut expected, false);
    assert_ne!(expected, below);
    assert_eq!(canvas.finish(), expected);
    let mut crossed = below;
    r.draw_layer(&ctx, &moving, &mut crossed, false);
    assert_ne!(crossed.get(0, 50), expected.get(0, 50));
}

#[test]
fn pointwise_adjustment_keeps_a_tile_and_samples_coverage_in_canvas_coordinates() {
    use crate::canvas::{Canvas, PointPixels};

    let (mut p, cid, comp) = setup();
    let mut provider = solid(&mut p, &comp, [0.2, 0.65, 0.4], 13, 9);
    provider.switches.video = false;
    provider.props.prop_mut("transform/position").unwrap().value = Value::Vec3([127.25, 34.75, 0.0]);
    let id = provider.id;
    let mut grade = solid(&mut p, &comp, [0.0; 3], 200, 100);
    grade.switches.adjustment = true;
    grade.switches.motion_blur = true;
    add_effect_200(&mut p, &mut grade, "ec.channel.invert", &[]);
    p.comp_mut(cid).unwrap().enable_motion_blur = true;
    p.comp_mut(cid).unwrap().layers.extend([grade.clone(), provider]);
    let clip = crate::color::PxRect { x0: 107, y0: 21, x1: 154, y1: 54 };
    let full = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let partial = Renderer { clip: Some(clip), ..full };
    let ctx = full.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let mut backdrop = crate::Image::new(200, 100);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        *px = [(i % 97) as f32 / 200.0, 0.2, 0.4, 0.7];
    }
    let base = backdrop.crop(107, 21, 47, 33);
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        grade.track_matte = Some(TrackMatte { layer: id, kind });
        let coverage = partial.make_adjustment_matte(&ctx, &grade, (200, 100)).unwrap();
        assert!(coverage.image.data.len() < base.data.len() / 2);
        let mut expected = backdrop.clone();
        full.draw_layer(&ctx, &grade, &mut expected, false);
        let expected = expected.crop(107, 21, 47, 33);
        assert_ne!(expected, base);
        let mut tile = Canvas::clipped(200, 100, clip);
        let (_, PointPixels::Floats(rows)) = tile.point_pixels(Some(clip)) else { panic!("expected float rows") };
        rows.copy_from_slice(&base.data);
        partial.draw_layer_reusing(&ctx, &grade, &mut tile, false, &mut None);
        assert_eq!(tile.point_pixels(Some(clip)).0, Some(clip));
        let got = tile.finish_part(clip);
        assert_eq!(got.data.len(), expected.data.len());
        assert!(got.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?}");
    }
}

/// An inert mask forces an independently placed white adjustment foot.
/// Compare it with the compact inverse, including rows wholly above/below
/// the stored pixels and the first unmasked pixel to the right.
#[test]
fn inverted_adjustment_patch_keeps_both_opaque_margins_without_a_canvas_allocation() {
    let (mut p, cid, comp) = setup();
    let mut provider = solid(&mut p, &comp, [0.8, 0.5, 0.25], 17, 9);
    provider.switches.video = false;
    provider.props.prop_mut("transform/position").unwrap().value = Value::Vec3([127.25, 34.75, 0.0]);
    provider.out_point = Tick::from_seconds_f64(0.75);
    let id = provider.id;
    let mut point = solid(&mut p, &comp, [0.0; 3], 200, 100);
    point.switches.adjustment = true;
    point.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
    let mut spatial = point.clone();
    add_effect_200(&mut p, &mut point, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut spatial, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
    let inert = build::mask(&mut Ids(&mut p.next_id), "Mask", ShapePath::rect([4.0, 6.0], 2.0, 3.0), MaskMode::None, [0; 3]);
    p.comp_mut(cid).unwrap().enable_motion_blur = true;
    p.comp_mut(cid).unwrap().layers.extend([provider, point.clone()]);
    let compact = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let full = Renderer { clip: Some(crate::color::PxRect { x0: 0, y0: 0, x1: 200, y1: 100 }), ..compact };
    let mut backdrop = crate::Image::new(200, 100);
    for (i, p) in backdrop.data.iter_mut().enumerate() {
        let v = (i * 73 % 1024) as f32 / 1023.0;
        *p = [0.4 * v, 0.2 * (1.0 - v), 0.35, 0.7];
    }
    for time in [Tick::ZERO, Tick::from_seconds_f64(1.0)] {
        let ctx = compact.ctx(cid, p.comp(cid).unwrap(), time);
        for kind in [MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            for layer in [&mut point, &mut spatial] {
                layer.track_matte = Some(TrackMatte { layer: id, kind });
                layer.switches.motion_blur = true;
                let mut reference = layer.clone();
                reference.props.sub_mut("masks").unwrap().children.push(inert.clone().into());
                let sparse = compact.make_adjustment_matte(&ctx, layer, (200, 100)).unwrap();
                let dense = full.make_adjustment_matte(&ctx, &reference, (200, 100)).unwrap();
                assert_eq!(dense.image.data.len(), backdrop.data.len());
                assert!(sparse.image.data.capacity() < dense.image.data.len() / 10);
                assert_eq!(sparse.image.is_empty(), time != Tick::ZERO);
                for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
                    layer.blend_mode = mode;
                    let (mut actual, mut expected) = (backdrop.clone(), backdrop.clone());
                    compact.draw_layer(&ctx, layer, &mut actual, false);
                    reference.blend_mode = mode;
                    full.draw_layer(&ctx, &reference, &mut expected, false);
                    assert_ne!(expected, backdrop);
                    assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?} {mode:?} at {time:?}");
                }
            }
        }
    }
}

#[test]
fn fused_burn_and_dodge_match_banded_grades_with_partial_alpha() {
    use crate::canvas::Canvas;

    let (mut p, id, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let mut a = solid(&mut p, &comp, [1.0; 3], 200, 100);
    let mut b = solid(&mut p, &comp, [1.0; 3], 200, 100);
    a.switches.adjustment = true;
    b.switches.adjustment = true;
    a.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
    add_effect_200(&mut p, &mut a, "ec.color.exposure", &[("master/exposure", Value::Scalar(0.4))]);
    add_effect_200(&mut p, &mut b, "ec.channel.invert", &[]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(id, &comp, Tick::ZERO);
    // A full-frame clip forces the banded reference even with the process flag on.
    let reference = Renderer { clip: Some(crate::color::PxRect { x0: 0, y0: 0, x1: 200, y1: 100 }), ..r };
    let mut pixels: Vec<_> = (0..20000)
        .map(|i| {
            let alpha = [255, 127, 255, 0, 255, 127, 255][i % 7];
            let [red, green, blue] = [i, i * 31, i / 7].map(|v| v as u8 & alpha);
            [red, green, blue, alpha]
        })
        .collect();
    pixels[17] = [1, 27, 33, 54]; // Rare alpha must go through the original blend.
    let canvas = |bytes| {
        if bytes {
            Canvas::shared(200, 100, std::sync::Arc::new(pixels.clone())).unwrap()
        } else {
            let mut img = crate::Image::new(200, 100);
            for (p, &codes) in img.data.iter_mut().zip(&pixels) {
                *p = effectcraft_raster::expand_u8(codes);
            }
            img.data[23][0] = img.data[23][0].next_up();
            Canvas::of(img)
        }
    };
    for mode in
        [BlendMode::ColorBurn, BlendMode::ClassicColorBurn, BlendMode::LinearBurn, BlendMode::ColorDodge, BlendMode::ClassicColorDodge, BlendMode::LinearDodge]
    {
        a.blend_mode = mode;
        let run = [(&a, ctx.opacity(&a) as f32), (&b, 1.0)];
        for bytes in [true, false] {
            let mut actual = canvas(bytes);
            assert!(!r.adjust_by_channel(&ctx, &run, &mut actual, false));
            assert!(r.adjust_by_channel(&ctx, &run, &mut actual, true));
            let mut expected = canvas(bytes);
            assert_eq!(reference.draw_adjustment_run(&ctx, &[&a, &b], &mut expected), 2);
            assert_eq!(actual.finish(), expected.finish(), "{mode:?} bytes={bytes}");
        }
    }
    b.blend_mode = BlendMode::LighterColor;
    assert!(!r.adjust_by_channel(&ctx, &[(&a, 1.0), (&b, 1.0)], &mut canvas(true), true));
}

#[test]
fn fused_window_grades_repair_rare_alpha_misses_in_local_coordinates() {
    use crate::canvas::{Canvas, PointPixels};

    let (mut p, id, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let mut a = solid(&mut p, &comp, [1.0; 3], 200, 100);
    let mut b = solid(&mut p, &comp, [1.0; 3], 200, 100);
    a.switches.adjustment = true;
    b.switches.adjustment = true;
    add_effect_200(&mut p, &mut a, "ec.color.exposure", &[("master/exposure", Value::Scalar(-1.3))]);
    add_effect_200(&mut p, &mut b, "ec.channel.invert", &[]);
    let clip = crate::color::PxRect { x0: 77, y0: 23, x1: 173, y1: 73 };
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.clip = Some(clip);
    let ctx = r.ctx(id, &comp, Tick::ZERO);
    let mut fill = Canvas::clipped(200, 100, clip);
    let (_, PointPixels::Floats(data)) = fill.point_pixels(Some(clip)) else { panic!("expected float window") };
    for (i, px) in data.iter_mut().enumerate() {
        *px = effectcraft_raster::expand_u8([i as u8, 83, 120, 255]);
    }
    data[1] = [0.12, 0.29, 0.04, 0.41];
    let mut expected = Canvas::clipped(200, 100, clip);
    let (_, PointPixels::Floats(reference)) = expected.point_pixels(Some(clip)) else { panic!("expected float window") };
    reference.copy_from_slice(data);
    r.draw_adjustment_run(&ctx, &[&a, &b], &mut expected);
    let expected = expected.finish_part(clip);
    assert_ne!(expected.data[1], data[1]);
    r.fuse_window_grades = true;
    assert!(r.adjust_by_channel(&ctx, &[(&a, 1.0), (&b, 1.0)], &mut fill, false));
    assert_eq!(fill.point_pixels(Some(clip)).0, Some(clip));
    assert_eq!(fill.finish_part(clip), expected);
    assert!(!r.adjust_by_channel(&ctx, &[(&a, 1.0)], &mut Canvas::new(200, 100), false));
}

#[test]
fn a_damage_request_excludes_a_distant_blur_but_keeps_its_halo() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [0.9, 0.3, 0.1], 20, 20);
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([30.0, 50.0, 0.0]);
    add_effect(&mut p, &mut layer, "ec.blur.gaussian", [20.0, 20.0], &[("blurriness", Value::Scalar(6.0))]);
    p.comp_mut(cid).unwrap().layers.push(layer);
    let full = every_layer_drawn(&p, cid, Tick::ZERO);
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    for (x, outside) in [(180, true), (40, false)] {
        let rect = crate::color::PxRect { x0: x, y0: 40, x1: x + 16, y1: 60 };
        r.clip = Some(rect);
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        assert_eq!(r.out_of_sight(&ctx, &ctx.comp.layers[0], (200, 100)), outside);
        let expected = full.crop(i64::from(x), 40, 16, 20);
        assert_eq!(expected.data.iter().any(|pixel| pixel[3] > 0.0), !outside);
        assert_eq!(r.comp_frame_cpu(cid, Tick::ZERO).data, expected.data);
    }
}

#[test]
fn translated_adjustment_matches_dense_coverage_without_a_white_plane() {
    let (mut p, cid, comp) = setup();
    let mut point = solid(&mut p, &comp, [0.0; 3], 80, 40);
    point.switches.adjustment = true;
    point.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
    let mut spatial = point.clone();
    add_effect_200(&mut p, &mut point, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut spatial, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
    let inert = build::mask(&mut Ids(&mut p.next_id), "Mask", ShapePath::rect([4.0, 6.0], 2.0, 3.0), MaskMode::None, [0; 3]);
    p.comp_mut(cid).unwrap().layers.push(point.clone());
    let renderer = Renderer::new(&p, &NoFootage, RenderOpts { backend: crate::Backend::Cpu, ..Default::default() });
    let ctx = renderer.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let mut backdrop = crate::Image::new(200, 100);
    for (i, px) in backdrop.data.iter_mut().enumerate() {
        *px = [(i % 97) as f32 / 200.0, 0.2, 0.4, 0.7];
    }
    for layer in [&mut point, &mut spatial] {
        for (x, y) in [(15.0, 8.0), (181.0, 95.0), (100.0, 50.0), (-100.0, 20.0), (15.25, 50.0)] {
            layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
            let coverage = renderer.make_adjustment_matte(&ctx, layer, (200, 100)).unwrap();
            assert_eq!(coverage.image.data.capacity() == 0, x.fract() == 0.0);
            let mut reference = layer.clone();
            reference.props.sub_mut("masks").unwrap().children.push(inert.clone().into());
            for mode in [BlendMode::Normal, BlendMode::Screen] {
                layer.blend_mode = mode;
                reference.blend_mode = mode;
                let (mut actual, mut expected) = (backdrop.clone(), backdrop.clone());
                renderer.draw_layer(&ctx, layer, &mut actual, false);
                renderer.draw_layer(&ctx, &reference, &mut expected, false);
                assert_eq!(expected != backdrop, x > 0.0);
                assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{mode:?} at {x}, {y}");
            }
        }
    }
}

#[test]
fn opaque_adjustment_on_cpu_fallback_blends_only_the_tile_intersection() {
    use crate::canvas::{Canvas, PointPixels};

    let (mut p, cid, comp) = setup();
    let mut grade = solid(&mut p, &comp, [0.0; 3], 80, 40);
    grade.switches.adjustment = true;
    grade.blend_mode = BlendMode::Screen;
    grade.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(47.0);
    grade.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.0, 50.0, 0.0]);
    add_effect_200(&mut p, &mut grade, "ec.channel.invert", &[]);
    let mut reference = grade.clone();
    let inert = build::mask(&mut Ids(&mut p.next_id), "Mask", ShapePath::rect([4.0, 6.0], 2.0, 3.0), MaskMode::None, [0; 3]);
    reference.props.sub_mut("masks").unwrap().children.push(inert.into());
    p.comp_mut(cid).unwrap().layers.push(grade.clone());
    let clip = crate::color::PxRect { x0: 107, y0: 21, x1: 154, y1: 54 };
    let full = Renderer::new(&p, &NoFootage, RenderOpts { backend: crate::Backend::Auto, ..Default::default() });
    let partial = Renderer { clip: Some(clip), ..full };
    let ctx = full.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    assert!(partial.make_adjustment_matte(&ctx, &grade, (200, 100)).unwrap().image.is_empty());
    let mut expected = crate::Image::new(200, 100);
    for (i, px) in expected.data.iter_mut().enumerate() {
        *px = [(i % 7) as f32 / 16.0, 0.2, 0.4, 0.7];
    }
    let base = expected.crop(107, 21, 47, 33);
    full.draw_layer(&ctx, &reference, &mut expected, false);
    let expected = expected.crop(107, 21, 47, 33);
    assert_ne!(expected, base);
    let mut tile = Canvas::clipped(200, 100, clip);
    let (_, PointPixels::Floats(rows)) = tile.point_pixels(Some(clip)) else { panic!("expected float rows") };
    rows.copy_from_slice(&base.data);
    partial.draw_layer_reusing(&ctx, &grade, &mut tile, false, &mut None);
    assert_eq!(tile.finish_part(clip), expected);
}
