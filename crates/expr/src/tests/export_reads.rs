use std::sync::Arc;

use effectcraft_render::ExprHost;

use super::{EvalCtx, Expressions, ItemId, LayerId, OPA, Project, ROT, Value, build, fx, secs};
use crate::runtime::{RUNS, SCRIPT_RUNS};

/// The VM entries and the charged runs are different quantities. The latter
/// must include every restart avoided by a direct host read.
fn run(host: &dyn ExprHost, p: &Project, id: ItemId, owner: LayerId, path: &str, time: f64) -> (Value, usize, usize) {
    let comp = p.comp(id).unwrap();
    let layer = comp.layer(owner).unwrap();
    let prop = layer.props.prop(path).unwrap();
    let ctx = EvalCtx::new(p, id, comp, secs(time));
    let value = prop.value_at(layer.layer_time(ctx.time));
    let before = SCRIPT_RUNS.with(|n| n.get());
    let result = host.eval(&ctx, layer, prop, &value).unwrap();
    (result, SCRIPT_RUNS.with(|n| n.get()) - before, RUNS.with(|n| n.get()))
}

#[test]
fn dynamic_time_and_parented_transform_reads_run_once_after_metadata_warms() {
    let mut f = fx();
    f.layer_mut(f.a).parent = Some(f.title);
    f.layer_mut(f.a).start_time = secs(1.0);
    f.layer_mut(f.a).stretch = -100.0;
    f.set_expr(
        f.b,
        ROT,
        "var a = thisComp.layer('A'), sum = 0;
         for (var i = 1; i <= 32; i++) {
             var t = time - i * (time < 0.5 ? 0.001 : 0.003);
             sum += a.transform.rotation.valueAtTime(t) + a.toComp([4, 3], t)[0];
         }
         sum",
    );
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let read = |host: &dyn ExprHost, time| run(host, &p, f.cid, f.b, ROT, time);
    let (first, _, _) = read(planned.as_ref(), 0.25);
    let (expected, restarts, budget) = read(&Expressions, 0.75);
    let (actual, entries, charged) = read(planned.as_ref(), 0.75);
    assert_ne!(first, expected, "the second evaluation must sample new times");
    assert_eq!(actual, expected);
    assert_eq!(entries, 1);
    assert!(entries < restarts);
    assert_eq!(charged, budget);
}

#[test]
fn nested_rig_reads_its_own_keys_and_another_comps_transform_without_restarting() {
    use super::{Expression, Keyframe, LayerSource, NoFootage, RenderOpts, Renderer};

    let mut f = fx();
    let other = f.p.items.values().find(|i| i.name == "Other").unwrap().id;
    let inner = &mut f.p.comp_mut(other).unwrap().layers[0];
    let owner = inner.id;
    let opacity = inner.props.prop_mut(OPA).unwrap();
    opacity.keys = vec![Keyframe::new(secs(0.0), Value::Scalar(80.0)), Keyframe::new(secs(1.0), Value::Scalar(100.0))];
    opacity.expr = Some(Expression {
        enabled: true,
        text: "var a = comp('Main').layer('A'), sum = 0;
               for (var i = 1; i <= 12; i++) {
                   var t = time - i * 0.001;
                   sum += valueAtTime(t) + a.transform.rotation.valueAtTime(t) + a.toComp([4, 3], t)[0];
               }
               sum / 36"
            .into(),
    });
    let main = f.p.comp(f.cid).unwrap().clone();
    let pre = build::layer(&mut f.p, &main, "Precomp", LayerSource::Comp { item: other }, (64, 32), None);
    f.p.comp_mut(f.cid).unwrap().layers.insert(0, pre);
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let read = |host: &dyn ExprHost, t| run(host, &p, other, owner, OPA, t);
    let first = read(planned.as_ref(), 0.25);
    let expected = read(&Expressions, 0.75);
    let actual = read(planned.as_ref(), 0.75);
    assert_ne!(first.0, expected.0);
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.2, expected.2);
    assert_eq!(actual.1, 1);
    assert!(actual.1 < expected.1);

    let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    let without = r.comp_frame(f.cid, secs(0.75));
    r.expr = Some(&Expressions);
    let reference = r.comp_frame(f.cid, secs(0.75));
    assert!(without.data != reference.data);
    r.expr = Some(planned.as_ref());
    assert!(r.comp_frame(f.cid, secs(0.75)).data == reference.data);
}

#[test]
fn retimed_source_rect_reads_inline_keys_but_keep_scripted_remaps() {
    use super::{Keyframe, Tick};
    use effectcraft_project::Property;

    let mut f = fx();
    f.layer_mut(f.a).stretch = 200.0;
    let mut remap = Property::new(f.p.next_id, "timeRemap", "Time Remap", Value::Scalar(0.0));
    f.p.next_id += 1;
    remap.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(2.0)), Keyframe::new(secs(1.0), Value::Scalar(0.0))];
    f.layer_mut(f.a).props.children.insert(0, remap.into());
    f.set_expr(
        f.b,
        ROT,
        "var a = thisComp.layer('A'), sum = 0;
         for (var i = 1; i <= 12; i++) {
             var t = a.sourceTime(time - i / 100);
             sum += t * a.sourceRectAtTime(t, true).width;
         }
         sum",
    );
    let (id, owner) = (f.cid, f.b);
    let compare = |p: Arc<Project>| {
        let planned = Expressions.for_export(&p, id).unwrap();
        let read = |host: &dyn ExprHost| run(host, &p, id, owner, ROT, 0.5);
        let expected = read(&Expressions);
        let actual = read(planned.as_ref());
        assert_eq!(actual.0, expected.0);
        assert_eq!(actual.2, expected.2);
        assert!(actual.1 < expected.1);
        actual
    };
    let keyed = compare(Arc::new(f.p.clone()));
    assert_eq!(keyed.1, 1);
    f.set_expr(f.a, "timeRemap", "value + 0.25");
    let scripted = compare(Arc::new(f.p));
    assert_ne!(scripted.0, keyed.0);
    assert!(scripted.1 > keyed.1);
}

#[test]
fn selector_keeps_unit_inputs_and_respects_instance_media() {
    use super::{SELECTOR_AMOUNT, opacity_selector, replacement_clip};
    use effectcraft_render::MediaOverride;

    let mut f = fx();
    let main = f.p.comp(f.cid).unwrap().clone();
    let (clip, replacement) = replacement_clip(&mut f.p, &main);
    let media = [MediaOverride::new(clip.id, replacement)];
    f.p.comp_mut(f.cid).unwrap().layers.push(clip);
    opacity_selector(
        &mut f,
        "var a = thisComp.layer('A'), sum = 0;
         for (var i = 1; i <= 12; i++) sum += a.transform.rotation.valueAtTime(time - i * textIndex / 1000);
         [sum / 12, selectorValue[1] * textIndex / textTotal, thisComp.layer('Clip').sourceRectAtTime(time).width]",
    );
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let comp = p.comp(f.cid).unwrap();
    let title = comp.layer(f.title).unwrap();
    let amount = title.props.prop(SELECTOR_AMOUNT).unwrap();
    let ctx = EvalCtx::new(&p, f.cid, comp, secs(0.5));
    let swapped = EvalCtx { media_overrides: &media, ..ctx };
    let read = |host: &dyn ExprHost, ctx: &EvalCtx, index| {
        let before = SCRIPT_RUNS.with(|n| n.get());
        let result = host.eval_text_selector(ctx, title, amount, index, 5, [20.0, 45.0, 90.0]).unwrap();
        (result, SCRIPT_RUNS.with(|n| n.get()) - before, RUNS.with(|n| n.get()))
    };
    let first = read(planned.as_ref(), &ctx, 0);
    let expected = read(&Expressions, &ctx, 3);
    let actual = read(planned.as_ref(), &ctx, 3);
    assert_ne!(first.0[0], actual.0[0]);
    assert_ne!(first.0[1], actual.0[1]);
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.2, expected.2);
    assert_eq!(actual.1, 1);
    assert!(actual.1 < expected.1);
    let replaced = read(planned.as_ref(), &swapped, 3);
    assert_eq!(replaced.0, read(&Expressions, &swapped, 3).0);
    assert_ne!(replaced.0[2], actual.0[2]);
    assert!(replaced.1 > actual.1);
}

#[test]
fn pre_expression_self_reads_use_the_current_snapshot_only() {
    let mut f = fx();
    f.set_expr(f.a, ROT, "valueAtTime(time - 0.125) + valueAtTime(time + 0.25)");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let read = |host: &dyn ExprHost, p: &Project| run(host, p, f.cid, f.a, ROT, 0.5);
    let (expected, _, budget) = read(&Expressions, &p);
    let (actual, entries, charged) = read(planned.as_ref(), &p);
    assert_eq!(actual, expected);
    assert_eq!(entries, 1);
    assert_eq!(charged, budget);

    let mut edited = p.as_ref().clone();
    let rotation = edited.comp_mut(f.cid).unwrap().layer_mut(f.a).unwrap().props.prop_mut(ROT).unwrap();
    rotation.keys.clear();
    rotation.value = Value::Scalar(7.0);
    let (changed, runs, _) = read(planned.as_ref(), &edited);
    assert_ne!(changed, actual);
    assert_eq!(changed, read(&Expressions, &edited).0);
    assert!(runs > entries);
}

#[test]
fn nested_reads_use_the_child_timeline_and_reject_replaced_projects() {
    let mut f = fx();
    f.set_expr(f.a, ROT, "var sum = 0; for (var i = 1; i <= 20; i++) sum += valueAtTime(time - i / 1000); sum");
    f.p.comp_mut(f.cid).unwrap().layers.retain(|l| l.id == f.a);
    let mut outer = super::Comp::new(200, 100, super::FrameRate::FPS_30, secs(2.0));
    let child = build::layer(&mut f.p, &outer, "Nested", super::LayerSource::Comp { item: f.cid }, (200, 100), None);
    outer.layers.push(child);
    let root = f.p.add_item("Outer", super::Label::Sandstone, None, super::ItemKind::Comp(outer.into()));
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, root).unwrap();
    let read = |host: &dyn ExprHost, p: &Project| run(host, p, f.cid, f.a, ROT, 0.5);
    let (expected, restarts, budget) = read(&Expressions, &p);
    let (actual, entries, charged) = read(planned.as_ref(), &p);
    assert_eq!(actual, expected);
    assert_eq!(entries, 1);
    assert!(entries < restarts);
    assert_eq!(charged, budget);

    // Exercise the renderer's precomp handoff too. A copied snapshot or
    // replaced host here would silently undo the improvement in a real job.
    let draw = |host: &dyn ExprHost| {
        let mut renderer = super::Renderer::new(&p, &super::NoFootage, super::RenderOpts { motion_blur: false, ..Default::default() });
        renderer.expr = Some(host);
        let before = SCRIPT_RUNS.with(|n| n.get());
        let image = renderer.comp_frame(root, secs(0.5));
        (image, SCRIPT_RUNS.with(|n| n.get()) - before)
    };
    let (reference, ordinary_runs) = draw(&Expressions);
    let (rendered, planned_runs) = draw(planned.as_ref());
    assert!(reference.data.iter().any(|pixel| pixel[3] > 0.0));
    assert!(reference.data == rendered.data);
    assert!(planned_runs > 0 && planned_runs < ordinary_runs);

    let mut edited = p.as_ref().clone();
    let rotation = edited.comp_mut(f.cid).unwrap().layer_mut(f.a).unwrap().props.prop_mut(ROT).unwrap();
    rotation.keys.clear();
    rotation.value = Value::Scalar(7.0);
    let (changed, runs, _) = read(planned.as_ref(), &edited);
    assert_ne!(changed, actual);
    assert_eq!(changed, read(&Expressions, &edited).0);
    assert!(runs > entries);
}

#[test]
fn selector_reads_keep_per_character_inputs_and_logical_charges() {
    let mut f = fx();
    super::opacity_selector(&mut f, "valueAtTime(time - textIndex / 100)[0] - selectorValue[1] + textTotal - textIndex");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let ctx = EvalCtx::new(&p, f.cid, p.comp(f.cid).unwrap(), secs(0.5));
    let title = ctx.comp.layer(f.title).unwrap();
    let amount = title.props.prop(super::SELECTOR_AMOUNT).unwrap();
    let read = |host: &dyn ExprHost, index, previous| {
        let before = SCRIPT_RUNS.with(|n| n.get());
        let result = host.eval_text_selector(&ctx, title, amount, index, 5, [0.0, previous, 0.0]).unwrap();
        (result, SCRIPT_RUNS.with(|n| n.get()) - before, RUNS.with(|n| n.get()))
    };
    for (index, previous) in [(0, 31.0), (3, 66.0)] {
        let (expected, restarts, budget) = read(&Expressions, index, previous);
        let (actual, entries, charged) = read(planned.as_ref(), index, previous);
        assert_eq!(actual, expected);
        assert_eq!(entries, 1);
        assert!(entries < restarts);
        assert_eq!(charged, budget);
    }
}

#[test]
fn a_parent_with_expression_driven_separated_position_stays_on_the_resolver() {
    let mut f = fx();
    let axis = build::Ids(&mut f.p.next_id).prop("positionX", "X Position", Value::Scalar(0.0));
    f.layer_mut(f.a).transform_mut().unwrap().children.push(axis.into());
    f.set_expr(f.a, "transform/positionX", "time * 100");
    f.layer_mut(f.title).parent = Some(f.a);
    f.set_expr(f.title, OPA, "toComp([0, 0], time - 0.1)[0] + thisComp.layer('A').transform.position.valueAtTime(time - 0.2)[0]");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let read = |host: &dyn ExprHost| run(host, &p, f.cid, f.title, OPA, 0.6);
    let expected = read(&Expressions);
    let actual = read(planned.as_ref());
    assert_eq!(actual.0, expected.0);
    assert_eq!(actual.2, expected.2);
    assert!(actual.1 > 1, "the nested scripts must still run");
}

#[test]
fn a_late_miss_cannot_reset_the_logical_pass_limit() {
    let mut f = fx();
    let text = format!("var x = 0; for (var i = 1; i <= {}; i++) x += valueAtTime(time - i / 10000); x", crate::MAX_PASSES);
    f.set_expr(f.a, ROT, &text);
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let ctx = EvalCtx::new(&p, f.cid, p.comp(f.cid).unwrap(), secs(0.5));
    let owner = ctx.comp.layer(f.a).unwrap();
    let prop = owner.props.prop(ROT).unwrap();
    let error = planned.eval(&ctx, owner, prop, &prop.value_at(ctx.time)).unwrap_err();
    assert!(error.contains("too many property reads"), "{error}");
}

#[test]
fn shutter_samples_of_a_solid_skip_restarts_but_charge_each_distinct_query() {
    let mut f = fx();
    f.set_expr(
        f.a,
        ROT,
        "var b = thisComp.layer('B'), sum = 0;
         for (var i = 0; i < 12; i++) {
             var c = b.sampleImage([i - 3.25, 20], [2, 1], true, time - i * 0.001);
             sum += c[2] * c[3];
         }
         sum",
    );
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let read = |host: &dyn ExprHost| run(host, &p, f.cid, f.a, ROT, 0.5);
    let (expected, restarts, budget) = read(&Expressions);
    let (actual, entries, charged) = read(planned.as_ref());
    assert!(expected.as_f64() > 0.0);
    assert_eq!(actual, expected);
    assert_eq!(entries, 1);
    assert!(entries < restarts);
    assert_eq!(charged, budget);
}

#[test]
fn a_masked_solid_can_only_skip_the_pre_effect_render() {
    let mut f = fx();
    f.set_expr(f.b, ROT, "thisComp.layer('A').sampleImage([2, 2], [0.5, 0.5], false)[3]");
    f.set_expr(f.title, ROT, "thisComp.layer('A').sampleImage([2, 2], [0.5, 0.5], true)[3]");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let compare = |owner| {
        let read = |host: &dyn ExprHost| run(host, &p, f.cid, owner, ROT, 0.5);
        let baseline = read(&Expressions);
        let actual = read(planned.as_ref());
        assert_eq!(actual.0, baseline.0);
        assert_eq!(actual.2, baseline.2);
        actual
    };
    let pre = compare(f.b);
    let post = compare(f.title);
    assert!(pre.0.as_f64() > post.0.as_f64());
    assert_eq!(pre.1, 1);
    assert!(post.1 > pre.1);
}

#[test]
fn solid_coverage_matches_rendered_pixel_bits_at_edges_and_the_work_cap() {
    use super::{ItemKind, LayerSource, NoFootage, RenderOpts, Renderer};
    use crate::sample::{Samples, uniform};

    let mut f = fx();
    let LayerSource::Solid { item } = f.p.comp(f.cid).unwrap().layer(f.b).unwrap().source else { panic!() };
    let ItemKind::Solid(solid) = &mut f.p.item_mut(item).unwrap().kind else { panic!() };
    solid.color = [0.123, 0.655, 0.876];
    solid.width = 41;
    solid.height = 37;

    let ctx = EvalCtx::new(&f.p, f.cid, f.p.comp(f.cid).unwrap(), secs(0.25));
    let layer = ctx.comp.layer(f.b).unwrap();
    let renderer = Renderer::new(&f.p, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    let grid = renderer.solid_grid(layer).unwrap();
    let mut samples = Samples::default();
    for post in [false, true] {
        for (point, radius) in [
            ([0.0, 0.0], [0.5, 0.5]),
            ([40.875, 36.75], [0.1, 0.2]),
            ([41.0, 37.0], [-2.5, -3.0]),
            ([22.125, 19.75], [23.5, 20.25]),
            ([-0.75, 4.0], [0.4, 0.0]),
            ([1e300, -1e300], [1.0, 1.0]),
            ([-2030.0, 4.5], [2070.0, 1.0]),
            ([2.5, 2060.0], [0.0, 2090.0]),
        ] {
            let reference = samples.sample_image(ctx, f.cid, layer, (point, radius), post, 0.25).unwrap();
            let direct = uniform(&grid, layer, point, radius, post).unwrap();
            assert_eq!(direct.map(f32::to_bits), reference.map(f32::to_bits), "{point:?} {radius:?} post={post}");
        }
    }
}

#[test]
fn a_solid_read_inside_two_mask_renders_still_obeys_the_sampling_depth_limit() {
    use super::{Expression, MaskMode, ShapePath, group_push};

    let mut f = fx();
    let mut mask = group_push(&mut f.p, |ids| build::mask(ids, "Mask", ShapePath::rect([10.0, 10.0], 10.0, 10.0), MaskMode::Add, [255, 0, 0]));
    let opacity = |text: &str| Some(Expression { text: text.into(), enabled: true });
    mask.prop_mut("opacity").unwrap().expr = opacity("100 * thisComp.layer('A').sampleImage([10, 10], [1, 1], false)[3]");
    f.layer_mut(f.b).props.sub_mut("masks").unwrap().children.push(mask.into());
    let outer = f.layer_mut(f.a).props.sub_mut("masks").unwrap().children[0].as_group_mut().unwrap();
    outer.prop_mut("opacity").unwrap().expr = opacity("100 * thisComp.layer('B').sampleImage([10, 10])[3]");
    // Both chains end at A's bare source. Only the longer one reaches the depth limit.
    f.set_expr(f.title, ROT, "thisComp.layer('A').sampleImage([10, 10])[3]");
    f.set_expr(f.shape, ROT, "thisComp.layer('B').sampleImage([10, 10])[3]");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let compare = |owner| {
        let read = |host: &dyn ExprHost| crate::sample::apart(|| run(host, &p, f.cid, owner, ROT, 0.5).0);
        let expected = read(&Expressions);
        assert_eq!(read(planned.as_ref()), expected);
        expected.as_f64()
    };
    assert!(compare(f.title) < compare(f.shape));
}

#[test]
fn scalar_proof_matches_the_vm_and_the_error_fallback() {
    for (script, keyed, allowed) in [
        ("value", true, true),
        (" value; ", false, true),
        ("75", false, true),
        ("75", true, false),
        ("74", false, false),
        ("075", false, false),
        ("value + time", false, false),
        ("value; time", true, false),
        ("valueAtTime(0)", true, false),
        ("random(100)", false, false),
    ] {
        let mut f = fx();
        f.set_expr(f.b, OPA, script);
        let opacity = f.layer_mut(f.b).props.prop_mut(OPA).unwrap();
        opacity.value = Value::Scalar(75.0);
        if keyed {
            opacity.keys = vec![super::Keyframe::new(secs(0.0), Value::Scalar(75.0)), super::Keyframe::new(secs(1.0), Value::Scalar(10.0))];
        }
        let p = Arc::new(f.p);
        let host = Expressions.for_export(&p, f.cid).unwrap();
        let layer = p.comp(f.cid).unwrap().layer(f.b).unwrap();
        let prop = layer.props.prop(OPA).unwrap();
        assert_eq!(host.preserves_scalar(prop), allowed, "{script}");
        if allowed {
            for t in [0.0, 0.25, 0.75, 1.0] {
                let (actual, ..) = run(host.as_ref(), &p, f.cid, f.b, OPA, t);
                assert_eq!(actual, prop.value_at(layer.layer_time(secs(t))), "{script} at {t}");
            }
        }
    }
}

/// A repeated scale result can look shareable even though executing its
/// script also writes a binding that another property reads. Compare the
/// whole sequence so a future change to scope rules applies to both hosts.
#[test]
fn identical_slider_results_preserve_later_expression_observations() {
    let mut f = fx();
    let scale = "transform/scale";
    for id in [f.title, f.shape] {
        f.set_expr(id, scale, r#"var s = thisComp.layer("A").effect(1)("Slider").value; [s, s, 100]"#);
    }
    f.set_expr(f.b, ROT, "var s = 11; s");
    f.set_expr(f.b, OPA, "typeof s === 'number' ? s : 0");
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let sequence = |host: &dyn ExprHost| {
        [(f.title, scale), (f.b, ROT), (f.b, OPA), (f.shape, scale), (f.b, OPA)].map(|(owner, path)| run(host, &p, f.cid, owner, path, 0.25).0)
    };
    let expected = sequence(&Expressions);
    assert_eq!(sequence(planned.as_ref()), expected);
}

/// Even with an immutable project and identical sample time, a scripted
/// slider can observe a binding written between two consumers' reads.
#[test]
fn scripted_slider_observes_intervening_writes_at_the_same_tick() {
    let mut f = fx();
    f.set_expr(f.a, "effects/#1/slider", "value + sliderBias");
    f.set_expr(f.b, ROT, "var sliderBias = 0; sliderBias");
    f.set_expr(f.b, OPA, "var sliderBias = 13; sliderBias");
    for owner in [f.title, f.shape] {
        f.set_expr(owner, ROT, r#"thisComp.layer("A").effect(1)("Slider").value"#);
    }
    let p = Arc::new(f.p);
    let planned = Expressions.for_export(&p, f.cid).unwrap();
    let sequence =
        |host: &dyn ExprHost| [(f.b, ROT), (f.title, ROT), (f.b, OPA), (f.shape, ROT)].map(|(owner, path)| run(host, &p, f.cid, owner, path, 0.25).0);
    let expected = sequence(&Expressions);
    assert_ne!(expected[1], expected[3]);
    assert_eq!(sequence(planned.as_ref()), expected);
}
