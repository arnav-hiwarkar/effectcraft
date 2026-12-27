//! Original synthetic masked card and shape scenes for the CPU effect plan.

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::{BitDepth, Comp, ItemId, ItemKind, LayerSource, MaskMode, Project, Solid, build};
use effectcraft_time::{FrameRate, Tick};

use super::EffectPlan;
use crate::pipeline::MASKED_SOURCE_BUILDS;
use crate::{EvalCtx, LayerCache, NoFootage, PropertyOverride, RenderOpts, Renderer};

fn scene(tail: &str) -> (Project, ItemId) {
    let mut p = Project::default();
    let mut comp = Comp::new(73, 49, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let solid = Solid { color: [0.4, 0.6, 0.8], width: 63, height: 41, pixel_aspect: 1.0 };
    let item = p.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut p, &comp, "Card", LayerSource::Solid { item }, (63, 41), None);
    let mut ids = build::Ids(&mut p.next_id);
    let mask = build::mask(&mut ids, "Inset", ShapePath::rect([30.0, 20.0], 35.0, 21.0), MaskMode::Add, [255, 0, 0]);
    layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    let mut effect = |name: &str| {
        let spec = effectcraft_effects::find(name).unwrap();
        effectcraft_effects::instantiate(spec, &mut ids, spec.name, [63.0, 41.0])
    };
    let mut blur = effect("ec.blur.gaussian");
    blur.get_mut("blurriness").unwrap().value = Value::Scalar(8.0);
    let mut finish = effect(tail);
    match tail {
        "ec.noise.noise" => finish.get_mut("amount").unwrap().value = Value::Scalar(30.0),
        "ec.transition.linearwipe" => {
            finish.get_mut("completion").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Scalar(15.0)), Keyframe::new(comp.frame_duration(), Value::Scalar(65.0))];
        }
        _ => {}
    }
    layer.props.sub_mut("effects").unwrap().children.extend([blur.into(), finish.into()]);
    comp.layers.push(layer);
    let id = p.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
    (p, id)
}

fn renderer<'a>(p: &'a Project, cache: &'a LayerCache, plan: &'a EffectPlan) -> Renderer<'a> {
    let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
    r.job = Some(1);
    r.cache = Some(cache);
    r.effect_plan = Some(plan);
    r
}

#[test]
fn planned_visibility_resamples_trims_and_rejects_changed_switches_and_snapshots() {
    let (mut p, id) = scene("ec.channel.invert");
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    // The solo cards are absent at both planning times. The ordinary
    // non-solo card must still be hidden throughout the gap.
    for i in 0..8 {
        let mut card = build::layer(&mut p, &comp, "Insert", comp.layers[0].source.clone(), (63, 41), None);
        card.switches.solo = true;
        card.switches.guide = i == 0;
        card.switches.video = i < 3;
        card.in_point = t;
        card.out_point = t + t;
        p.comp_mut(id).unwrap().layers.push(card);
    }
    // Even when there is no room for a canvas, the switch plan can run.
    let (cache, plan) = (LayerCache::new(1024), EffectPlan::default());
    let mut r = renderer(&p, &cache, &plan);
    r.opts.guides = false;
    r.prepare_effects(id, &[Tick::ZERO, t + t]);
    let reference = Renderer::new(&p, &NoFootage, r.opts);
    for at in [Tick::ZERO, t, t + Tick(1), t + t] {
        let ctx = r.eval_ctx(id, at).unwrap();
        assert_eq!(r.planned_visible(&ctx).unwrap(), reference.visible_layers(&ctx));
        assert_eq!(r.comp_frame_cpu(id, at), reference.comp_frame_cpu(id, at));
    }
    r.opts.guides = true;
    let ctx = r.eval_ctx(id, t).unwrap();
    assert!(r.planned_visible(&ctx).is_none());
    assert!(r.visible_layers(&ctx).len() > reference.visible_layers(&ctx).len());

    // Same job, IDs and stack size, different copy-on-write composition.
    p.comp_mut(id).unwrap().layers[2].in_point = Tick::ZERO;
    let mut edited = renderer(&p, &cache, &plan);
    edited.opts.guides = false;
    let ctx = edited.eval_ctx(id, Tick::ZERO).unwrap();
    assert!(edited.planned_visible(&ctx).is_none());
    assert!(!edited.visible_layers(&ctx).is_empty());
    assert_eq!(edited.comp_frame_cpu(id, ctx.time), Renderer::new(&p, &NoFootage, edited.opts).comp_frame_cpu(id, ctx.time));
}

#[test]
fn overlapping_stack_preserves_order_inside_and_outside_the_shared_trim() {
    let (mut p, id) = scene("ec.channel.invert");
    let comp = p.comp_mut(id).unwrap();
    comp.layers[0].in_point = Tick(-10);
    comp.layers[0].out_point = Tick(20);
    let template = comp.layers[0].clone();
    for _ in 1..20 {
        comp.layers.push(template.clone());
    }
    // Without guides the remaining spans coincide. With guides the entire
    // stack is active only from tick 2 through tick 6.
    comp.layers[5].switches.guide = true;
    comp.layers[5].in_point = Tick(2);
    comp.layers[5].out_point = Tick(7);
    for guides in [false, true] {
        let (cache, plan) = (LayerCache::new(0), EffectPlan::default());
        let mut r = renderer(&p, &cache, &plan);
        r.opts.guides = guides;
        r.prepare_effects(id, &[Tick(3), Tick(4)]);
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        for time in [2, 7, 6, 1, -11, -10, 19, 20] {
            let ctx = r.eval_ctx(id, Tick(time)).unwrap();
            let planned = r.planned_visible(&ctx).unwrap();
            let live = reference.visible_layers(&ctx);
            assert_eq!(planned.len(), live.len(), "at {time}, guides {guides}");
            assert!(planned.iter().zip(live).all(|(a, b)| std::ptr::eq(*a, b)), "stack order at {time}, guides {guides}");
        }

        // The edit keeps the job, layer IDs, layer count and every trim.
        let mut edited = p.clone();
        edited.comp_mut(id).unwrap().layers.swap(5, 12);
        let mut stale = renderer(&edited, &cache, &plan);
        stale.opts = r.opts;
        let ctx = stale.eval_ctx(id, Tick(3)).unwrap();
        assert!(stale.planned_visible(&ctx).is_none());
        assert_eq!(stale.visible_layers(&ctx), Renderer::new(&edited, &NoFootage, r.opts).visible_layers(&ctx));
    }
}

#[test]
fn sparse_visibility_matches_the_live_stack_at_cuts_and_out_of_order() {
    let (mut p, id) = scene("ec.channel.invert");
    let comp = p.comp_mut(id).unwrap();
    let template = comp.layers[0].clone();
    // Preserve duplicate IDs. Slots 63/64, 127/128, 191/192 and 255
    // overlap across word boundaries. The non-solo original stays hidden
    // even between inserts, including both planning samples.
    for i in 1_i64..256 {
        let mut card = template.clone();
        card.switches.solo = true;
        card.switches.guide = i == 64 || i % 19 == 6;
        card.switches.video = i % 23 != 9;
        let slot = if i % 32 == 31 { 0 } else { i % 32 };
        card.in_point = Tick(slot * 4 - 40);
        card.out_point = match i {
            3 => card.in_point,
            4 => Tick(-100),
            _ => card.in_point + Tick(4),
        };
        comp.layers.push(card);
    }
    for guides in [false, true] {
        let (cache, plan) = (LayerCache::new(0), EffectPlan::default());
        let mut r = renderer(&p, &cache, &plan);
        r.opts.guides = guides;
        r.prepare_effects(id, &[Tick(-101), Tick(101)]);
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        for time in [84, -41, -40, 83, -36, -37, -40, 0, 100].into_iter().chain((-101..=101).rev()) {
            let ctx = r.eval_ctx(id, Tick(time)).unwrap();
            let planned = r.planned_visible(&ctx).unwrap();
            let live = reference.visible_layers(&ctx);
            assert_eq!(planned.len(), live.len(), "at {time}, guides {guides}");
            assert!(planned.iter().zip(live).all(|(a, b)| std::ptr::eq(*a, b)), "stack order at {time}, guides {guides}");
        }
        r.job = Some(2);
        let ctx = r.eval_ctx(id, Tick(-40)).unwrap();
        assert!(r.planned_visible(&ctx).is_none());
        assert_eq!(r.visible_layers(&ctx), reference.visible_layers(&ctx));
    }
}

#[test]
fn oversized_visibility_plan_falls_back_without_truncating_the_stack() {
    let (mut p, id) = scene("ec.channel.invert");
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    for _ in 0..300 {
        let mut hidden = build::layer(&mut p, &comp, "Off", LayerSource::Null, (1, 1), None);
        hidden.switches.video = false;
        p.comp_mut(id).unwrap().layers.push(hidden);
    }
    let late = build::layer(&mut p, &comp, "Last", comp.layers[0].source.clone(), (63, 41), None);
    p.comp_mut(id).unwrap().layers.push(late);
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    let ctx = r.eval_ctx(id, t).unwrap();
    assert!(r.planned_visible(&ctx).is_none());
    assert_eq!(r.visible_layers(&ctx), Renderer::new(&p, &NoFootage, r.opts).visible_layers(&ctx));
}

#[test]
fn planned_blur_is_shared_but_wipe_and_clock_noise_still_move() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for tail in ["ec.transition.linearwipe", "ec.noise.noise"] {
            let (mut p, id) = scene(tail);
            p.settings.bit_depth = depth;
            let (cache, plan) = (LayerCache::default(), EffectPlan::default());
            let r = renderer(&p, &cache, &plan);
            let times = [Tick::ZERO, p.comp(id).unwrap().frame_duration()];
            MASKED_SOURCE_BUILDS.set(0);
            r.prepare_effects(id, &times);
            let prepared = MASKED_SOURCE_BUILDS.get();
            assert!(prepared > 0, "materialise before the first worker");
            let frames = times.map(|t| r.comp_frame(id, t));
            assert_eq!(MASKED_SOURCE_BUILDS.get(), prepared, "neither worker should rebuild the masked source");
            assert_ne!(frames[0], frames[1], "{tail} must remain live");
            let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
            for (frame, t) in frames.iter().zip(times) {
                assert_eq!(frame, &reference.comp_frame(id, t));
                assert!(frame.data.iter().any(|px| px[3] > 0.0 && px[3] < 1.0));
            }
        }
    }
}

fn replace_blur(p: &mut Project, id: ItemId, index: usize, effect: &str) {
    let spec = effectcraft_effects::find(effect).unwrap();
    let replacement = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [63.0, 41.0]);
    p.comp_mut(id).unwrap().layers[index].props.sub_mut("effects").unwrap().children[0] = replacement.into();
}

#[test]
fn held_mask_and_tint_stop_before_the_first_animated_grade() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, id) = scene("ec.color.brightnesscontrast");
        replace_blur(&mut p, id, 0, "ec.color.tint");
        p.settings.bit_depth = depth;
        let t = p.comp(id).unwrap().frame_duration();
        p.comp_mut(id).unwrap().layers[0].props.prop_mut("effects/#2/brightness").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Scalar(-35.0)), Keyframe::new(t + t, Value::Scalar(25.0))];
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        MASKED_SOURCE_BUILDS.set(0);
        r.prepare_effects(id, &[Tick::ZERO, t]);
        let prepared = MASKED_SOURCE_BUILDS.get();
        let ctx = r.eval_ctx(id, t + t).unwrap();
        let (input, first) = r.planned_input(&ctx, &ctx.comp.layers[0]).unwrap();
        assert_eq!(first, 1);
        let times = [t + t, Tick::ZERO, t];
        let frames = times.map(|at| r.comp_frame(id, at));
        assert_eq!(MASKED_SOURCE_BUILDS.get(), prepared);
        assert_ne!(frames[0], frames[1]);
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        assert_eq!(input.img, reference.layer_input(&ctx, &ctx.comp.layers[0], first).unwrap().img);
        for (frame, at) in frames.iter().zip(times) {
            assert_eq!(frame, &reference.comp_frame(id, at));
        }
    }
}

#[test]
fn graded_card_rejects_late_motion_expressions_and_global_filters_before_drawing() {
    for case in ["mask", "placement", "shutter", "expression", "global"] {
        let (mut p, id) = scene("ec.transition.linearwipe");
        replace_blur(&mut p, id, 0, if case == "global" { "ec.color.autolevels" } else { "ec.color.brightnesscontrast" });
        let t = p.comp(id).unwrap().frame_duration();
        let layer = &mut p.comp_mut(id).unwrap().layers[0];
        match case {
            "mask" | "placement" => {
                let (path, moved) = if case == "mask" {
                    ("masks/#1/path", Value::Path(ShapePath::rect([20.0, 10.0], 15.0, 9.0)))
                } else {
                    ("transform/position", Value::Vec3([13.0, 17.0, 0.0]))
                };
                let prop = layer.props.prop_mut(path).unwrap();
                prop.keys = vec![Keyframe::new(t, prop.value.clone()), Keyframe::new(t + t, moved)];
            }
            "shutter" => layer.switches.motion_blur = true,
            "expression" => {
                layer.props.prop_mut("effects/#1/brightness").unwrap().expr = Some(effectcraft_project::Expression { text: "time".into(), enabled: true });
            }
            _ => {}
        }
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        MASKED_SOURCE_BUILDS.set(0);
        r.prepare_effects(id, &[Tick::ZERO, t]);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), 0, "{case}");
    }
}

fn sparse_blur() -> (Project, ItemId) {
    let (mut p, id) = scene("ec.blur.fastbox");
    let item = p.comp(id).unwrap().layers[0].source.item().unwrap();
    let ItemKind::Solid(solid) = &mut p.item_mut(item).unwrap().kind else { panic!("solid") };
    (solid.width, solid.height) = (513, 257);
    let comp = p.comp_mut(id).unwrap();
    let t = comp.frame_duration();
    let layer = &mut comp.layers[0];
    layer.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([277.5, 149.0, 0.0]);
    layer.props.prop_mut("masks/#1/path").unwrap().value = Value::Path(ShapePath::rect([277.5, 149.0], 25.0, 13.0));
    for path in ["effects/#1/repeatEdge", "effects/#2/repeatEdge"] {
        layer.props.prop_mut(path).unwrap().value = Value::Bool(false);
    }
    layer.props.prop_mut("effects/#2/radius").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.5)), Keyframe::new(t, Value::Scalar(4.25))];
    (p, id)
}

#[test]
fn prepared_blur_keeps_only_the_mask_window_and_the_static_filter_margin() {
    let (p, id) = sparse_blur();
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    let times = [ctx.time, ctx.comp.frame_duration()];
    r.prepare_effects(id, &times);
    let (buf, first) = r.planned_input(&ctx, layer).unwrap();
    let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let complete = reference.layer_input(&ctx, layer, first).unwrap();
    assert!(buf.img.data.len() * 4 < complete.img.data.len());
    assert!(buf.offset[0] < complete.offset[0] && buf.offset[1] < complete.offset[1]);
    let frames = times.map(|at| r.comp_frame_cpu(id, at));
    assert_ne!(frames[0], frames[1]);
    for (frame, at) in frames.iter().zip(times) {
        assert_eq!(frame, &reference.comp_frame_cpu(id, at));
    }
}

#[test]
fn a_moving_solid_can_share_the_static_mask_before_its_first_animated_blur() {
    let (mut p, id) = sparse_blur();
    let comp = p.comp_mut(id).unwrap();
    comp.enable_motion_blur = true;
    let t = comp.frame_duration();
    let layer = &mut comp.layers[0];
    layer.switches.motion_blur = true;
    layer.props.sub_mut("effects").unwrap().children.truncate(1);
    layer.props.prop_mut("effects/#1/blurriness").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(1.5)), Keyframe::new(t + t, Value::Scalar(10.0))];
    layer.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(-8.0)), Keyframe::new(t + t, Value::Scalar(17.0))];
    layer.props.prop_mut("transform/scale").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([110.0, 75.0, 100.0])), Keyframe::new(t + t, Value::Vec3([80.0, 130.0, 100.0]))];
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, t).unwrap();
    let layer = &ctx.comp.layers[0];
    let times = [Tick::ZERO, t];
    r.prepare_effects(id, &times);
    let (input, _) = r.planned_input(&ctx, layer).unwrap();
    assert!(input.img.data.len() < 513 * 257 / 4);
    assert!(r.placement(&ctx, layer, &input).matrices.len() > 1);
    drop(input);

    let rect = crate::color::PxRect { x0: 21, y0: 13, x1: 52, y1: 38 };
    MASKED_SOURCE_BUILDS.set(0);
    let clipped = r.comp_region(id, t, rect);
    let frames = times.map(|at| r.comp_frame_cpu(id, at));
    assert_eq!(MASKED_SOURCE_BUILDS.get(), 0, "neither the clip nor the full frames should rasterize the mask again");
    assert_ne!(frames[0], frames[1]);
    let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
    for (frame, at) in frames.iter().zip(times) {
        assert_eq!(frame, &reference.comp_frame_cpu(id, at));
    }
    assert_eq!(clipped, frames[1].crop(21, 13, 31, 25));
    cache.clear();
    assert!(r.planned_input(&ctx, layer).is_none());
    assert_eq!(r.comp_frame_cpu(id, t + t), reference.comp_frame_cpu(id, t + t));

    // An animated mask cannot be baked, even with equal endpoint values.
    let path = p.comp_mut(id).unwrap().layers[0].props.prop_mut("masks/#1/path").unwrap();
    let moved = Value::Path(ShapePath::rect([289.0, 140.0], 25.0, 13.0));
    path.keys = vec![Keyframe::new(Tick::ZERO, path.value.clone()), Keyframe::new(t, moved), Keyframe::new(t + t, path.value.clone())];
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    MASKED_SOURCE_BUILDS.set(0);
    r.prepare_effects(id, &[Tick::ZERO, t + t]);
    assert_eq!(MASKED_SOURCE_BUILDS.get(), 0, "reject a moving mask before speculative rasterization");
    let ctx = r.eval_ctx(id, t).unwrap();
    assert!(r.planned_input(&ctx, &ctx.comp.layers[0]).is_none());
    assert_eq!(r.comp_frame_cpu(id, t), Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame_cpu(id, t));
}

#[test]
fn eviction_never_pins_or_rebuilds_a_speculative_input() {
    let (p, id) = scene("ec.noise.noise");
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, Tick::ZERO).unwrap();
    let times = [ctx.time, ctx.comp.frame_duration()];
    r.prepare_effects(id, &times);
    let layer = &ctx.comp.layers[0];
    assert!(r.planned_input(&ctx, layer).is_some());
    cache.clear();
    MASKED_SOURCE_BUILDS.set(0);
    r.prepare_effects(id, &times);
    assert!(r.planned_input(&ctx, layer).is_none());
    assert_eq!(MASKED_SOURCE_BUILDS.get(), 0);
    let actual = r.comp_frame(id, times[1]);
    assert!(MASKED_SOURCE_BUILDS.get() > 0, "the ordinary path should take over");
    assert_eq!(actual, Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame(id, times[1]));
}

#[test]
fn a_plan_rejects_instance_overrides_and_edits_outside_the_snapshot() {
    let (mut p, id) = scene("ec.noise.noise");
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    r.prepare_effects(id, &[ctx.time, ctx.comp.frame_duration()]);
    assert!(r.planned_input(&ctx, layer).is_some());
    let prop = layer.props.prop("effects/#1/blurriness").unwrap().uid;
    let overrides = [PropertyOverride { layer: layer.id, prop, value: Value::Scalar(0.0), keys: vec![], font: false }];
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    assert!(r.planned_input(&instance, layer).is_none());
    let item = layer.source.item().unwrap();
    if let ItemKind::Solid(s) = &mut p.item_mut(item).unwrap().kind {
        s.color = [1.0, 0.0, 0.0];
    }
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, Tick::ZERO).unwrap();
    assert!(r.planned_input(&ctx, &ctx.comp.layers[0]).is_none());
    assert_eq!(r.comp_frame(id, ctx.time), Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame(id, ctx.time));
}

#[test]
fn matching_samples_are_insufficient_proof_and_dynamic_cover_is_refused() {
    for tail in ["ec.noise.noise", "ec.generate.fill"] {
        let (mut p, id) = scene(tail);
        let t = p.comp(id).unwrap().frame_duration();
        let layer = &mut p.comp_mut(id).unwrap().layers[0];
        if tail == "ec.noise.noise" {
            // Both planned samples see the same blur. A third frame changes it.
            layer.props.prop_mut("effects/#1/blurriness").unwrap().keys = vec![Keyframe::new(t, Value::Scalar(8.0)), Keyframe::new(t + t, Value::Scalar(0.0))];
        } else {
            layer.props.prop_mut("effects/#2/invert").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Bool(false)), Keyframe::new(t, Value::Bool(true))];
        }
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        MASKED_SOURCE_BUILDS.set(0);
        r.prepare_effects(id, &[Tick::ZERO, t]);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), 0, "reject before drawing");
        let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
        for at in [Tick::ZERO, t, t + t] {
            assert_eq!(r.comp_frame(id, at), reference.comp_frame(id, at));
        }
    }
}

#[test]
fn a_zero_blur_or_insufficient_budget_spends_no_speculative_draw() {
    for (radius, budget) in [(0.0, 1 << 20), (8.0, 1024)] {
        let (mut p, id) = scene("ec.noise.noise");
        p.comp_mut(id).unwrap().layers[0].props.prop_mut("effects/#1/blurriness").unwrap().value = Value::Scalar(radius);
        let (cache, plan) = (LayerCache::new(budget), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        MASKED_SOURCE_BUILDS.set(0);
        r.prepare_effects(id, &[Tick::ZERO, p.comp(id).unwrap().frame_duration()]);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), 0);
        assert_eq!(r.comp_frame(id, Tick::ZERO), Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame(id, Tick::ZERO));
    }
}

#[test]
fn shape_placement_is_part_of_the_prefix_at_reduced_resolution() {
    let (mut p, id) = scene("ec.transition.linearwipe");
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    let mut shape = build::layer(&mut p, &comp, "Badge", LayerSource::Shape, (comp.width, comp.height), None);
    let mut ids = build::Ids(&mut p.next_id);
    let rect = build::shape_rect(&mut ids, [20.0, 12.0], [0.0, 0.0], 2.0);
    let fill = build::shape_fill(&mut ids, [0.7, 0.2, 0.3, 1.0]);
    let group = build::shape_group(&mut ids, "Badge", vec![rect, fill]);
    shape.props.sub_mut("contents").unwrap().children.push(group.into());
    shape.props.sub_mut("effects").unwrap().children = comp.layers[0].effects().unwrap().children.clone();
    p.comp_mut(id).unwrap().layers[0] = shape;
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let mut r = renderer(&p, &cache, &plan);
    r.opts.scale = 0.5;
    r.prepare_effects(id, &[Tick::ZERO, t]);
    let ctx = r.eval_ctx(id, t).unwrap();
    assert!(r.planned_input(&ctx, &ctx.comp.layers[0]).is_some());
    let reference = Renderer::new(&p, &NoFootage, r.opts);
    for at in [Tick::ZERO, t] {
        assert_eq!(r.comp_frame(id, at), reference.comp_frame(id, at));
    }

    let mut moved = p.clone();
    moved.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([18.0, 24.0, 0.0])), Keyframe::new(t, Value::Vec3([45.0, 24.0, 0.0]))];
    let mut old = renderer(&moved, &cache, &plan);
    old.opts = r.opts;
    let ctx = old.eval_ctx(id, t).unwrap();
    assert!(old.planned_input(&ctx, &ctx.comp.layers[0]).is_none());
    let fresh = EffectPlan::default();
    let mut new = renderer(&moved, &cache, &fresh);
    new.opts = r.opts;
    new.prepare_effects(id, &[Tick::ZERO, t]);
    assert!(new.planned_input(&ctx, &ctx.comp.layers[0]).is_none());
    assert_eq!(new.comp_frame(id, t), Renderer::new(&moved, &NoFootage, r.opts).comp_frame(id, t));
}

// Original scene built from the masked card. Move the card's effects onto an
// adjustment and put a moving accent above it, outside the adjusted composite.
fn adjusted(tail: &str) -> (Project, ItemId) {
    let (mut p, id) = scene(tail);
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    let item = comp.layers[0].source.item().unwrap();
    let mut grade = build::layer(&mut p, &comp, "Grade", LayerSource::Solid { item }, (63, 41), None);
    grade.switches.adjustment = true;
    grade.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.0);
    grade.props.sub_mut("effects").unwrap().children = std::mem::take(&mut p.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap().children);
    let solid = Solid { color: [0.95, 0.2, 0.3], width: 9, height: 7, pixel_aspect: 1.0 };
    let item = p.add_item("Accent", Label::Red, None, ItemKind::Solid(solid));
    let mut accent = build::layer(&mut p, &comp, "Accent", LayerSource::Solid { item }, (9, 7), None);
    accent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([12.5, 16.25, 0.0])), Keyframe::new(t + t, Value::Vec3([47.25, 20.5, 0.0]))];
    let layers = &mut p.comp_mut(id).unwrap().layers;
    layers.insert(0, grade);
    layers.insert(0, accent);
    (p, id)
}

#[test]
fn a_moving_foreground_reuses_the_adjusted_canvas_in_blend_space() {
    use crate::pipeline::ADJUSTMENT_PASSES;
    use effectcraft_raster::Pack;

    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, id) = adjusted("ec.channel.invert");
        p.settings.bit_depth = depth;
        p.settings.blend_linear = depth != BitDepth::Bpc8;
        let t = p.comp(id).unwrap().frame_duration();
        let times = [Tick::ZERO, t, t + t];
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        ADJUSTMENT_PASSES.set(0);
        r.prepare_effects(id, &times);
        let prepared = ADJUSTMENT_PASSES.get();
        assert!(prepared > 0);
        let frames = times.map(|at| r.comp_frame(id, at));
        let packed = r.comp_frame_cpu_packed(id, t, Pack::Straight);
        assert_eq!(ADJUSTMENT_PASSES.get(), prepared, "no repeated adjustment work");
        assert_ne!(frames[0], frames[1]);
        assert!(frames[0].data.iter().any(|px| px[3] > 0.0 && px[3] < 1.0));
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        for (frame, at) in frames.iter().zip(times) {
            assert_eq!(frame, &reference.comp_frame(id, at));
        }
        assert_eq!(packed, reference.comp_frame_cpu_packed(id, t, Pack::Straight));
    }
}

#[test]
fn complete_grade_run_is_reused_until_an_adjacent_adjustment_enters() {
    use crate::pipeline::ADJUSTMENT_PASSES;
    use effectcraft_raster::Pack;

    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, id) = adjusted("ec.channel.invert");
        p.settings.bit_depth = depth;
        p.settings.blend_linear = depth != BitDepth::Bpc8;
        let comp = p.comp(id).unwrap().clone();
        let t = comp.frame_duration();
        let solid = Solid { color: [1.0; 3], width: comp.width, height: comp.height, pixel_aspect: 1.0 };
        let item = p.add_item("Coverage", Label::Red, None, ItemKind::Solid(solid));
        p.comp_mut(id).unwrap().layers.remove(1);
        for (name, start) in [("ec.color.tint", Tick::ZERO), ("ec.channel.invert", Tick::ZERO), ("ec.color.tint", t + t)] {
            let mut grade = build::layer(&mut p, &comp, "Grade", LayerSource::Solid { item }, (comp.width, comp.height), None);
            grade.switches.adjustment = true;
            grade.in_point = start;
            grade.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(67.0);
            let spec = effectcraft_effects::find(name).unwrap();
            let effect = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [73.0, 49.0]);
            grade.props.sub_mut("effects").unwrap().children.push(effect.into());
            p.comp_mut(id).unwrap().layers.insert(1, grade);
        }
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        ADJUSTMENT_PASSES.set(0);
        r.prepare_effects(id, &[Tick::ZERO, t]);
        let prepared = ADJUSTMENT_PASSES.get();
        assert!(prepared > 0);
        let a = r.comp_frame(id, Tick::ZERO);
        let b = r.comp_frame_cpu_packed(id, t, Pack::Straight);
        assert_eq!(ADJUSTMENT_PASSES.get(), prepared);
        let late = r.eval_ctx(id, t + t).unwrap();
        assert!(r.planned_backdrop(&late, &r.visible_layers(&late)).is_none());
        let c = r.comp_frame(id, late.time);
        assert!(ADJUSTMENT_PASSES.get() > prepared);
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        assert_eq!(a, reference.comp_frame(id, Tick::ZERO));
        assert_eq!(b, reference.comp_frame_cpu_packed(id, t, Pack::Straight));
        assert_eq!(c, reference.comp_frame(id, late.time));

        // If the run already differs on the second demand, don't draw it.
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        ADJUSTMENT_PASSES.set(0);
        r.prepare_effects(id, &[t, t + t]);
        assert_eq!(ADJUSTMENT_PASSES.get(), 0);
    }
}

#[test]
fn an_in_point_below_the_adjustment_invalidates_the_visible_prefix() {
    use crate::pipeline::ADJUSTMENT_PASSES;

    let (mut p, id) = adjusted("ec.channel.invert");
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    let mut late = build::layer(&mut p, &comp, "Late", comp.layers[0].source.clone(), (9, 7), None);
    late.in_point = t + t;
    p.comp_mut(id).unwrap().layers.insert(2, late);
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    ADJUSTMENT_PASSES.set(0);
    r.comp_frame(id, t);
    assert_eq!(ADJUSTMENT_PASSES.get(), 0);
    assert_eq!(r.damage(id, t, t + t, &crate::cache::DrawnRects::default()), crate::cache::Damage::Whole);
    let frame = r.comp_frame(id, t + t);
    assert!(ADJUSTMENT_PASSES.get() > 0);
    assert_eq!(frame, Renderer::new(&p, &NoFootage, r.opts).comp_frame(id, t + t));
}

#[test]
fn a_cut_between_equal_length_backgrounds_never_shares_damage_across_the_cut() {
    use crate::pipeline::ADJUSTMENT_PASSES;

    let (mut p, id) = adjusted("ec.channel.invert");
    p.settings.bit_depth = BitDepth::Bpc8;
    let comp = p.comp(id).unwrap().clone();
    let t = comp.frame_duration();
    let cut = t + t;
    let solid = Solid { color: [0.9, 0.7, 0.2], width: 63, height: 41, pixel_aspect: 1.0 };
    let item = p.add_item("Second card", Label::Red, None, ItemKind::Solid(solid));
    let mut second = build::layer(&mut p, &comp, "Second card", LayerSource::Solid { item }, (63, 41), None);
    second.in_point = cut;
    let layers = &mut p.comp_mut(id).unwrap().layers;
    layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([12.5, 16.25, 0.0])), Keyframe::new(cut + cut, Value::Vec3([47.25, 20.5, 0.0]))];
    layers[2].out_point = cut;
    layers.push(second);

    let times = [Tick::ZERO, t, cut, cut + t];
    for separate_batches in [true, false] {
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        if separate_batches {
            r.prepare_effects(id, &times[..2]);
            r.prepare_effects(id, &times[2..]);
        } else {
            r.prepare_effects(id, &times);
        }
        let shared = |a, b| {
            let a = r.eval_ctx(id, a).unwrap();
            let b = r.eval_ctx(id, b).unwrap();
            r.shared_backdrop_end(&a, &b, &r.visible_layers(&a), &r.visible_layers(&b))
        };
        assert!(shared(Tick::ZERO, t).is_some());
        assert!(shared(cut, cut + t).is_some());
        assert!(shared(t, cut).is_none());
        ADJUSTMENT_PASSES.set(0);
        let frames = times.map(|at| r.comp_frame(id, at));
        assert_eq!(ADJUSTMENT_PASSES.get(), 0);
        let reference = Renderer::new(&p, &NoFootage, r.opts);
        for (at, frame) in times.into_iter().zip(frames) {
            assert_eq!(frame, reference.comp_frame(id, at));
        }
        cache.clear();
        ADJUSTMENT_PASSES.set(0);
        r.prepare_effects(id, &times);
        assert_eq!(ADJUSTMENT_PASSES.get(), 0);
        assert!(shared(cut, cut + t).is_none());
        assert_eq!(r.comp_frame(id, cut), reference.comp_frame(id, cut));
    }

    // The first canvas remains resident, but a smaller budget no longer
    // has room to start a second full-precision draw alongside it.
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    r.prepare_effects(id, &times[..2]);
    cache.set_budget(4 * comp.width as usize * comp.height as usize * size_of::<effectcraft_raster::Px>());
    ADJUSTMENT_PASSES.set(0);
    r.prepare_effects(id, &times[2..]);
    assert_eq!(ADJUSTMENT_PASSES.get(), 0);
    let ctx = r.eval_ctx(id, cut).unwrap();
    assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_none());
}

#[test]
fn remapped_children_stay_live_and_only_a_visible_card_spends_the_insert_slot() {
    use crate::pipeline::ADJUSTMENT_PASSES;

    let (mut p, id) = adjusted("ec.channel.invert");
    let comp = p.comp(id).unwrap().clone();
    let at = |i: i64| Tick(i * comp.frame_duration().0);
    let mut inner = Comp::new(73, 49, FrameRate::FPS_30, comp.duration);
    inner.preserve_frame_rate = true;
    let mut dot = build::layer(&mut p, &inner, "Dot", comp.layers[0].source.clone(), (9, 7), None);
    dot.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(at(0), Value::Vec3([18.5, 17.5, 0.0])), Keyframe::new(at(2), Value::Vec3([35.5, 30.5, 0.0]))];
    inner.layers.push(dot);
    let item = p.add_item("Nested", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut nested = build::layer(&mut p, &comp, "Nested", LayerSource::Comp { item }, (73, 49), None);
    nested.in_point = at(2);
    nested.out_point = at(5);
    let mut remap = build::Ids(&mut p.next_id).prop("timeRemap", "Time Remap", Value::Scalar(0.0));
    remap.keys = vec![Keyframe::new(at(0), Value::Scalar(0.0)).hold(), Keyframe::new(at(4), Value::Scalar(at(2).seconds()))];
    nested.props.children.push(effectcraft_project::Node::Prop(remap));
    let mut insert = build::layer(&mut p, &comp, "Visible card", comp.layers[0].source.clone(), (9, 7), None);
    insert.in_point = at(5);
    insert.out_point = at(7);
    let layers = &mut p.comp_mut(id).unwrap().layers;
    layers.insert(2, nested);
    layers.insert(2, insert);
    for layer in layers.iter_mut() {
        layer.switches.solo = true;
    }
    for i in 0..3 {
        let mut ignored = build::layer(&mut p, &comp, "Excluded", comp.layers[0].source.clone(), (9, 7), None);
        ignored.in_point = at(2);
        ignored.out_point = at(5);
        ignored.switches.solo = i == 0;
        ignored.switches.video = i != 0;
        p.comp_mut(id).unwrap().layers.push(ignored);
    }
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    r.prepare_effects(id, &[at(0), at(1)]);
    ADJUSTMENT_PASSES.set(0);
    r.prepare_effects(id, &[at(2), at(3)]);
    assert_eq!(ADJUSTMENT_PASSES.get(), 0);
    r.prepare_effects(id, &[at(5), at(6)]);
    assert!(ADJUSTMENT_PASSES.get() > 0);
    let reference = Renderer::new(&p, &NoFootage, r.opts);
    for i in [6, 2, 3, 4, 5, 7, 0] {
        let ctx = r.eval_ctx(id, at(i)).unwrap();
        let visible = r.visible_layers(&ctx);
        assert_eq!(visible, reference.visible_layers(&ctx));
        assert_eq!(r.planned_backdrop(&ctx, &visible).is_some(), !(2..5).contains(&i));
        assert_eq!(r.comp_frame(id, at(i)), reference.comp_frame(id, at(i)));
    }
    assert_ne!(r.comp_frame(id, at(3)), r.comp_frame(id, at(4)));

    // Both edits preserve every layer ID and the number of stack entries.
    for solo in [false, true] {
        let mut edited = p.clone();
        let switches = &mut edited.comp_mut(id).unwrap().layers[2].switches;
        switches.solo = solo;
        switches.video = !solo;
        let r = renderer(&edited, &cache, &plan);
        let ctx = r.eval_ctx(id, at(5)).unwrap();
        assert!(r.planned_visible(&ctx).is_none());
        assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_none());
        assert_eq!(r.comp_frame(id, ctx.time), Renderer::new(&edited, &NoFootage, r.opts).comp_frame(id, ctx.time));
    }
}

#[test]
fn late_motion_and_clock_effects_cannot_be_baked_into_a_background() {
    for tail in ["ec.channel.invert", "ec.noise.noise"] {
        let (mut p, id) = adjusted(tail);
        let t = p.comp(id).unwrap().frame_duration();
        if tail == "ec.channel.invert" {
            p.comp_mut(id).unwrap().layers[2].props.prop_mut("transform/opacity").unwrap().keys =
                vec![Keyframe::new(t, Value::Scalar(100.0)), Keyframe::new(t + t, Value::Scalar(25.0))];
        }
        let (cache, plan) = (LayerCache::default(), EffectPlan::default());
        let r = renderer(&p, &cache, &plan);
        r.prepare_effects(id, &[Tick::ZERO, t]);
        let ctx = r.eval_ctx(id, t + t).unwrap();
        assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_none());
        assert_eq!(r.comp_frame(id, ctx.time), Renderer::new(&p, &NoFootage, r.opts).comp_frame(id, ctx.time));
    }
}

#[test]
fn a_changed_solid_or_eviction_returns_to_live_compositing() {
    let (mut p, id) = adjusted("ec.channel.invert");
    let t = p.comp(id).unwrap().frame_duration();
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    let before = r.comp_frame(id, t);
    let item = p.comp(id).unwrap().layers[2].source.item().unwrap();
    let ItemKind::Solid(s) = &mut p.item_mut(item).unwrap().kind else { panic!("expected a solid source") };
    s.color = [0.8, 0.1, 0.3];
    let r = renderer(&p, &cache, &plan);
    let after = r.comp_frame(id, t);
    assert_ne!(before, after);
    assert_eq!(after, Renderer::new(&p, &NoFootage, r.opts).comp_frame(id, t));
    let fresh = EffectPlan::default();
    let r = renderer(&p, &cache, &fresh);
    let ctx = r.eval_ctx(id, t).unwrap();
    r.prepare_effects(id, &[Tick::ZERO, t]);
    assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_some());
    cache.clear();
    r.prepare_effects(id, &[Tick::ZERO, t]);
    assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_none());
    assert_eq!(after, r.comp_frame(id, t));
}

#[test]
fn deferred_pairs_start_with_the_adjusted_background_even_outside_the_mover() {
    use effectcraft_raster::Pack;

    let (mut p, id) = adjusted("ec.channel.invert");
    p.settings.bit_depth = BitDepth::Bpc8;
    let comp = p.comp_mut(id).unwrap();
    comp.width = 74;
    comp.height = 50;
    let t = comp.frame_duration();
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let reference = Renderer::new(&p, &NoFootage, r.opts);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    let held = cache.stats().bytes;
    assert!(held > 0 && held < std::mem::size_of_val(reference.comp_frame(id, t).data.as_slice()));

    for at in [t, Tick::ZERO, t + t] {
        for to in [Pack::Straight, Pack::Over([0.15, 0.26, 0.8]), Pack::Alpha, Pack::Premultiplied] {
            let want = reference.comp_frame_cpu_packed(id, at, to);
            let actual = r.comp_frame_cpu_packed_with(id, at, to, |rows| {
                let mut out = Vec::new();
                let mut scratch = Vec::new();
                for pair in 0..rows.size().1 as usize / 2 {
                    assert_eq!(rows.draw_pair(pair, &mut scratch), 0..rows.size().0 as usize);
                    out.extend_from_slice(scratch.as_flattened());
                }
                Some(out)
            });
            assert_eq!(actual.unwrap(), want);
            // A declining sink must still have the original canvas available.
            let declined = r.comp_frame_cpu_packed_with(id, at, to, |rows| {
                assert_eq!(rows.draw_pair(0, &mut Vec::new()), 0..rows.size().0 as usize);
                None::<()>
            });
            assert_eq!(declined.unwrap_err(), want);
        }
    }
    cache.forget_job();
    let ctx = r.eval_ctx(id, t).unwrap();
    assert!(r.planned_backdrop(&ctx, &r.visible_layers(&ctx)).is_none());
}

#[test]
fn a_borrowed_background_survives_eviction_only_for_the_current_draw() {
    use crate::memory::MemoryHolder;
    use effectcraft_raster::Pack;

    let (mut p, id) = adjusted("ec.channel.invert");
    p.settings.bit_depth = BitDepth::Bpc8;
    let comp = p.comp_mut(id).unwrap();
    comp.width = 74;
    comp.height = 50;
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    let ctx = r.eval_ctx(id, Tick::ZERO).unwrap();
    r.prepare_effects(id, &[ctx.time, ctx.comp.frame_duration()]);
    let visible = r.visible_layers(&ctx);
    let (canvas, _) = r.planned_backdrop(&ctx, &visible).unwrap();
    assert_eq!(cache.drop_oldest(), 0, "a live row consumer owns these bytes");
    let rows = canvas.byte_rows(Pack::Straight).unwrap();
    let mut first = Vec::new();
    assert_eq!(rows.draw_pair(10, &mut first), 0..rows.size().0 as usize);
    cache.clear();
    assert!(r.planned_backdrop(&ctx, &visible).is_none());
    let mut after = Vec::new();
    assert_eq!(rows.draw_pair(10, &mut after), 0..rows.size().0 as usize);
    assert_eq!(after, first);
}

#[test]
fn a_mover_over_a_fixed_blur_only_replaces_its_old_and_new_footprints() {
    use crate::cache::{Damage, DrawnRects};
    use crate::pipeline::ADJUSTMENT_PASSES;
    use effectcraft_raster::Pack;

    let (mut p, id) = adjusted("ec.channel.invert");
    p.settings.bit_depth = BitDepth::Bpc8;
    let comp = p.comp_mut(id).unwrap();
    let t = comp.frame_duration();
    comp.layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([27.5, 34.25, 0.0])), Keyframe::new(t, Value::Vec3([36.25, 47.5, 0.0]))];
    let (cache, plan, rects) = (LayerCache::default(), EffectPlan::default(), DrawnRects::default());
    let r = renderer(&p, &cache, &plan);
    let reference = Renderer::new(&p, &NoFootage, r.opts);
    let mut rebuilt = reference.comp_frame(id, Tick::ZERO);
    let target = reference.comp_frame(id, t);
    assert_eq!(r.damage(id, Tick::ZERO, t, &rects), Damage::Whole);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    let Damage::Rect(rect) = r.damage(id, Tick::ZERO, t, &rects) else { panic!("expected a local change above the blur") };
    assert!(rect.x0 > 0 && rect.y0 > 0 && rect.y1 == target.height);
    let want = target.crop(i64::from(rect.x0), i64::from(rect.y0), rect.x1 - rect.x0, rect.y1 - rect.y0);
    ADJUSTMENT_PASSES.set(0);
    let patch = r.comp_region(id, t, rect);
    assert_eq!(patch, want);
    for y in 0..patch.height {
        for x in 0..patch.width {
            rebuilt.set(rect.x0 + x, rect.y0 + y, patch.get(i64::from(x), i64::from(y)));
        }
    }
    assert_eq!(rebuilt, target);
    for to in [Pack::Straight, Pack::Alpha, Pack::Premultiplied, Pack::Over([0.3, 0.2, 0.1])] {
        assert_eq!(r.comp_region_packed(id, t, rect, to), want.packed(to));
    }
    assert_eq!(ADJUSTMENT_PASSES.get(), 0);

    // The rectangle has already been scheduled when the cache is cleared.
    cache.clear();
    assert_eq!(r.comp_region_packed(id, t, rect, Pack::Straight), want.packed(Pack::Straight));
    assert!(ADJUSTMENT_PASSES.get() > 0);
    assert_eq!(r.damage(id, Tick::ZERO, t, &rects), Damage::Whole);
}

#[test]
fn a_cover_does_not_spend_the_effect_budget_before_a_reveal() {
    let (mut p, id) = sparse_blur();
    let comp = p.comp(id).unwrap().clone();
    let size = (comp.width, comp.height);
    let solid = Solid { color: [0.2, 0.1, 0.8], width: size.0, height: size.1, pixel_aspect: 1.0 };
    let item = p.add_item("Panel", Label::Red, None, ItemKind::Solid(solid));
    let mut cover = build::layer(&mut p, &comp, "Panel", LayerSource::Solid { item }, size, None);
    let t = comp.frame_duration();
    cover.out_point = t;
    p.comp_mut(id).unwrap().layers.insert(0, cover);
    let (cache, plan) = (LayerCache::default(), EffectPlan::default());
    let r = renderer(&p, &cache, &plan);
    MASKED_SOURCE_BUILDS.set(0);
    r.prepare_effects(id, &[Tick::ZERO, t]);
    assert_eq!(MASKED_SOURCE_BUILDS.get(), 0);
    let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let frames = [Tick::ZERO, t].map(|at| r.comp_frame_cpu(id, at));
    assert_ne!(frames[0], frames[1]);
    assert_eq!(frames, [Tick::ZERO, t].map(|at| reference.comp_frame_cpu(id, at)));
}
