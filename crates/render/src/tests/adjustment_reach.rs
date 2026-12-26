use super::*;
use crate::{EvalCtx, NoFootage, RenderOpts, Renderer};
use effectcraft_project::{Expression, Layer, Node};

/// Observe the actual backdrop passed to the effects. Pixel equality alone
/// would also pass if the renderer always cloned the whole canvas.
fn backdrop(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> (u32, u32) {
    let mut canvas = crate::Image::filled(200, 100, [0.12, 0.3, 0.5, 0.8]);
    crate::layers::ADJUSTMENT_INPUT.set(None);
    r.draw_layer(ctx, layer, &mut canvas, false);
    crate::layers::ADJUSTMENT_INPUT.get().unwrap()
}

#[test]
fn one_unbounded_step_in_the_middle_requires_the_full_backdrop() {
    let (mut p, cid, comp) = setup();
    let mut base = solid(&mut p, &comp, [1.0; 3], 23, 17);
    base.switches.adjustment = true;
    add_effect_200(&mut p, &mut base, "ec.generate.fill", &[("opacity", Value::Scalar(40.0))]);
    let mut bounded = base.clone();
    add_effect_200(&mut p, &mut bounded, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, &comp, Tick::ZERO);
    let local = backdrop(&r, &ctx, &base);
    let halo = backdrop(&r, &ctx, &bounded);
    assert!(local.0 < halo.0 && local.1 < halo.1);
    assert!(halo.0 < 200 && halo.1 < 100);

    for id in [
        "ec.blur.directional",
        "ec.blur.radial",
        "ec.stylize.glow",
        "ec.distort.displacementmap",
        "ec.distort.turbulentdisplace",
        "unknown.effect",
    ] {
        let mut layer = base.clone();
        add_effect_200(&mut p, &mut layer, if id == "unknown.effect" { "ec.channel.invert" } else { id }, &[]);
        if id == "unknown.effect" {
            let Node::Group(g) = &mut layer.props.sub_mut("effects").unwrap().children[1] else { panic!() };
            g.kind = effectcraft_project::GroupKind::Effect { effect: id.into() };
        }
        add_effect_200(&mut p, &mut layer, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, &comp, Tick::ZERO);
        assert_eq!(backdrop(&r, &ctx, &layer), (200, 100), "{id}");
        let Node::Group(g) = &mut layer.props.sub_mut("effects").unwrap().children[1] else { panic!() };
        g.enabled = false;
        assert_eq!(backdrop(&r, &ctx, &layer), halo, "disabled {id}");
    }
}

#[test]
fn a_running_sum_cannot_change_the_rounding_at_a_key_threshold() {
    let (mut p, cid, comp) = setup();
    for (id, amount, value) in [("ec.blur.gaussian", "blurriness", 14.0), ("ec.blur.fastbox", "radius", 1.5)] {
        let mut layer = solid(&mut p, &comp, [1.0; 3], 23, 17);
        layer.switches.adjustment = true;
        add_effect_200(&mut p, &mut layer, id, &[(amount, Value::Scalar(value))]);
        add_effect_200(&mut p, &mut layer, "ec.key.luma", &[("threshold", Value::Scalar(110.0))]);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, &comp, Tick::ZERO);
        assert_eq!(backdrop(&r, &ctx, &layer), (200, 100), "{id}");
        layer.props.prop_mut(&format!("effects/#1/{amount}")).unwrap().value = Value::Scalar(0.0);
        assert!(backdrop(&r, &ctx, &layer).0 < 200);
    }
}

#[test]
fn source_composite_crops_only_a_pixel_aligned_original() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 23, 17);
    layer.switches.adjustment = true;
    add_effect_200(&mut p, &mut layer, "ec.channel.invert", &[]);
    add_effect_200(&mut p, &mut layer, "ec.channel.cccomposite", &[]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, &comp, Tick::ZERO);
    let small = backdrop(&r, &ctx, &layer);
    assert!(small.0 < 200 && small.1 < 100);
    let scaled = Renderer::new(&p, &NoFootage, RenderOpts { scale: 0.75, ..Default::default() });
    assert_eq!(backdrop(&scaled, &scaled.ctx(cid, &comp, Tick::ZERO), &layer), (200, 100));
    // Even a missing reference could resolve on a later render.
    layer.props.prop_mut("effects/#2/topLayer").unwrap().value = Value::Layer(Some(999));
    assert_eq!(backdrop(&r, &ctx, &layer), (200, 100));
}

#[test]
fn a_key_can_be_local_for_only_one_sample_or_instance() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 23, 17);
    layer.switches.adjustment = true;
    add_effect_200(&mut p, &mut layer, "ec.key.luma", &[("threshold", Value::Scalar(110.0))]);
    let end = Tick::from_seconds_f64(1.0);
    let feather = layer.props.prop_mut("effects/#1/edgeFeather").unwrap();
    feather.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(3.0))];
    let overrides = [crate::PropertyOverride { layer: layer.id, prop: feather.uid, value: Value::Scalar(2.0), keys: vec![], font: false }];
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, &comp, Tick::ZERO);
    let local = backdrop(&r, &ctx, &layer);
    assert!(local.0 < 200 && local.1 < 100);
    assert_eq!(backdrop(&r, &r.ctx(cid, &comp, end), &layer), (200, 100));
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    assert_eq!(backdrop(&r, &instance, &layer), (200, 100));
    layer.props.prop_mut("effects/#1/edgeFeather").unwrap().expr = Some(Expression { text: "value".into(), enabled: true });
    assert_eq!(backdrop(&r, &ctx, &layer), (200, 100));
}

#[test]
fn fill_may_crop_through_a_coverage_mask_only_when_it_does_not_read_the_mask() {
    let (mut p, cid, comp) = setup();
    let mut layer = solid(&mut p, &comp, [1.0; 3], 23, 17);
    layer.switches.adjustment = true;
    let mask = build::mask(&mut Ids(&mut p.next_id), "Mask", ShapePath::rect([12.0, 8.0], 12.0, 8.0), MaskMode::Add, [255, 0, 0]);
    layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    add_effect_200(&mut p, &mut layer, "ec.generate.fill", &[]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, &comp, Tick::ZERO);
    let local = backdrop(&r, &ctx, &layer);
    assert!(local.0 < 200 && local.1 < 100);
    layer.props.prop_mut("effects/#1/allMasks").unwrap().value = Value::Bool(true);
    assert_eq!(backdrop(&r, &ctx, &layer), (200, 100));
    layer.props.prop_mut("effects/#1/allMasks").unwrap().value = Value::Bool(false);
    layer.props.prop_mut("effects/#1/fillMask").unwrap().value = Value::Scalar(1.0);
    assert_eq!(backdrop(&r, &ctx, &layer), (200, 100));
}
