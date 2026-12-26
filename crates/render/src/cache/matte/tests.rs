use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, MaskMode, Project, Solid, build};
use effectcraft_time::{FrameRate, Tick};

use crate::layers::WINDOW_MATRICES;
use crate::memory::MemoryHolder;
use crate::{EvalCtx, Image, LayerCache, NoFootage, PropertyOverride, RenderOpts, Renderer};

const SIZE: (u32, u32) = (64, 48);

fn scene() -> (Project, ItemId) {
    let mut p = Project::default();
    let mut c = Comp::new(SIZE.0, SIZE.1, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let solid = Solid { width: SIZE.0, height: SIZE.1, color: [0.0; 3], pixel_aspect: 1.0 };
    let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
    let mut l = build::layer(&mut p, &c, "Grade", LayerSource::Solid { item }, SIZE, None);
    l.switches.adjustment = true;
    l.switches.motion_blur = false;
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([32.5, 23.75, 0.0]);
    let keys = |a, b| vec![Keyframe::new(Tick::ZERO, Value::Scalar(a)), Keyframe::new(c.frame_duration(), Value::Scalar(b))];
    l.props.prop_mut("transform/opacity").unwrap().keys = keys(100.0, 65.0);
    let mut ids = build::Ids(&mut p.next_id);
    let mut mask = build::mask(&mut ids, "Mask", ShapePath::rect([18.0, 24.0], 24.0, 32.0), MaskMode::Add, [255, 0, 0]);
    mask.get_mut("feather").unwrap().value = Value::Vec2([5.0, 4.0]);
    l.props.sub_mut("masks").unwrap().children.push(mask.into());
    let spec = effectcraft_effects::find("ec.color.brightnesscontrast").unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [64.0, 48.0]);
    fx.get_mut("brightness").unwrap().keys = keys(40.0, -30.0);
    l.props.sub_mut("effects").unwrap().children.push(fx.into());
    c.layers.push(l);
    let id = p.add_item("Comp", Label::Red, None, ItemKind::Comp(c.into()));
    (p, id)
}

fn renderer<'a>(p: &'a Project, cache: &'a LayerCache) -> Renderer<'a> {
    let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
    r.cache = Some(cache);
    r.job = Some(1);
    r
}

#[test]
fn only_coverage_is_reused_over_a_changing_backdrop_and_grade() {
    let (p, id) = scene();
    let cache = LayerCache::default();
    let r = renderer(&p, &cache);
    let c = p.comp(id).unwrap();
    let render = |r: &Renderer, t, value| {
        let mut image = Image::filled(SIZE.0, SIZE.1, [value, 0.4, 0.5, 1.0]);
        WINDOW_MATRICES.set(0);
        r.draw_layer(&r.ctx(id, c, t), &c.layers[0], &mut image, false);
        (image, WINDOW_MATRICES.get())
    };
    let (cold, built) = render(&r, Tick::ZERO, 0.2);
    let (warm, rebuilt) = render(&r, c.frame_duration(), 0.6);
    assert!(rebuilt < built, "the second draw should skip placement");
    let reference = Renderer::new(&p, &NoFootage, RenderOpts::default());
    assert_eq!(cold, render(&reference, Tick::ZERO, 0.2).0);
    assert_eq!(warm, render(&reference, c.frame_duration(), 0.6).0);
    assert_ne!(cold.get(18, 24)[1], warm.get(18, 24)[1], "the grade must still change");
}

#[test]
fn instance_override_and_animated_mask_do_not_inherit_a_prepared_image() {
    let (mut p, id) = scene();
    let cache = LayerCache::default();
    let r = renderer(&p, &cache);
    let c = p.comp(id).unwrap();
    let ctx = r.ctx(id, c, Tick::ZERO);
    let l = &c.layers[0];
    let left = r.adjustment_matte(&ctx, l, SIZE).unwrap();
    let path = l.masks().unwrap().groups().next().unwrap().get("path").unwrap();
    let right = Value::Path(ShapePath::rect([46.0, 24.0], 24.0, 32.0));
    let overrides = [PropertyOverride { layer: l.id, prop: path.uid, value: right.clone(), keys: vec![], font: false }];
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    let moved = r.adjustment_matte(&instance, l, SIZE).unwrap();
    assert_ne!(left, moved);
    assert_eq!(*moved, r.make_adjustment_matte(&instance, l, SIZE).unwrap());

    let t = c.frame_duration();
    let keys = vec![Keyframe::new(Tick::ZERO, path.value.clone()), Keyframe::new(t, right)];
    let layer = &mut p.comp_mut(id).unwrap().layers[0];
    layer.props.prop_mut("masks/#1/path").unwrap().keys = keys;
    let r = renderer(&p, &cache);
    let ctx = r.ctx(id, p.comp(id).unwrap(), Tick::ZERO);
    let layer = &ctx.comp.layers[0];
    assert_eq!(r.adjustment_matte(&ctx, layer, SIZE).unwrap(), left);
    assert_eq!(r.adjustment_matte(&ctx.at(t), layer, SIZE).unwrap(), moved);
}

#[test]
fn changing_solid_aspect_moves_the_matte_without_editing_the_layer() {
    let (mut p, id) = scene();
    let cache = LayerCache::default();
    let placed = |p: &Project| {
        let r = renderer(p, &cache);
        let ctx = r.ctx(id, p.comp(id).unwrap(), Tick::ZERO);
        let l = &ctx.comp.layers[0];
        let matte = r.adjustment_matte(&ctx, l, SIZE).unwrap();
        assert_eq!(*matte, r.make_adjustment_matte(&ctx, l, SIZE).unwrap());
        matte
    };
    let before = placed(&p);
    let item = p.comp(id).unwrap().layers[0].source.item().unwrap();
    if let ItemKind::Solid(s) = &mut p.item_mut(item).unwrap().kind {
        s.pixel_aspect = 1.5;
    }
    assert_ne!(before, placed(&p));
}

#[test]
fn deferred_passes_jobs_and_memory_pressure_bound_reuse() {
    let (p, id) = scene();
    let cache = LayerCache::default();
    let mut r = renderer(&p, &cache);
    let ctx = r.ctx(id, p.comp(id).unwrap(), Tick::ZERO);
    let l = &ctx.comp.layers[0];
    cache.set_gate(Some(Arc::new(AtomicBool::new(true))));
    let deferred = r.adjustment_matte(&ctx, l, SIZE).unwrap();
    assert_eq!(cache.bytes(), 0);
    cache.set_gate(None);
    let first = r.adjustment_matte(&ctx, l, SIZE).unwrap();
    assert!(!Arc::ptr_eq(&first, &deferred));
    assert!(Arc::ptr_eq(&first, &r.adjustment_matte(&ctx, l, SIZE).unwrap()));
    assert_eq!(cache.drop_oldest(), 0, "a draw still holds it");
    r.job = Some(2);
    let second = r.adjustment_matte(&ctx, l, SIZE).unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    drop(first);
    assert!(cache.drop_oldest() > 0);
    assert!(cache.bytes() > 0);
    cache.forget_job();
    assert_eq!(cache.bytes(), 0);
    cache.set_budget(0);
    assert_eq!(r.adjustment_matte(&ctx, l, SIZE).unwrap(), second);
    assert_eq!(cache.bytes(), 0);
}

#[test]
fn still_track_reuses_coverage_but_not_the_grade_provider_edits_or_inactive_time() {
    use effectcraft_project::{MatteKind, TrackMatte};

    let (mut p, id) = scene();
    let comp = p.comp(id).unwrap().clone();
    let solid = Solid { width: 26, height: 18, color: [0.8, 0.25, 0.1], pixel_aspect: 1.0 };
    let item = p.add_item("Provider", Label::Red, None, ItemKind::Solid(solid));
    let mut provider = build::layer(&mut p, &comp, "Provider", LayerSource::Solid { item }, (26, 18), None);
    let step = comp.frame_duration();
    provider.out_point = step + step;
    provider.switches.video = false;
    provider.switches.motion_blur = true;
    provider.props.prop_mut("transform/position").unwrap().value = Value::Vec3([18.25, 22.75, 0.0]);
    let c = p.comp_mut(id).unwrap();
    c.enable_motion_blur = true;
    let grade = &mut c.layers[0];
    grade.switches.motion_blur = true;
    grade.props.prop_mut("transform/opacity").unwrap().keys.clear();
    grade.track_matte = Some(TrackMatte { layer: provider.id, kind: MatteKind::LumaInverted });
    c.layers.push(provider);

    let cache = LayerCache::default();
    let sample = |p: &Project, t: Tick, value: f32| {
        let r = renderer(p, &cache);
        let ctx = r.ctx(id, p.comp(id).unwrap(), t);
        let layer = &ctx.comp.layers[0];
        let coverage = r.adjustment_matte(&ctx, layer, SIZE).unwrap();
        let reference = Renderer::new(p, &NoFootage, RenderOpts::default());
        assert_eq!(*coverage, reference.make_adjustment_matte(&ctx, layer, SIZE).unwrap());
        let mut expected = Image::filled(SIZE.0, SIZE.1, [value, 0.3, 0.5, 1.0]);
        let mut actual = expected.clone();
        reference.draw_layer(&ctx, layer, &mut expected, false);
        r.draw_layer(&ctx, layer, &mut actual, false);
        assert_eq!(actual, expected);
        (coverage, actual)
    };
    let (cold, first) = sample(&p, Tick::ZERO, 0.2);
    let (warm, second) = sample(&p, step, 0.6);
    assert!(Arc::ptr_eq(&cold, &warm));
    assert_ne!(first.get(18, 22)[1], second.get(18, 22)[1]);
    assert_ne!(sample(&p, step + step, 0.6).0, warm);

    let ItemKind::Solid(s) = &mut p.item_mut(item).unwrap().kind else { panic!("solid") };
    s.color = [0.0, 1.0, 0.0];
    let (green, _) = sample(&p, step, 0.6);
    assert_ne!(green, warm);
    let provider = &mut p.comp_mut(id).unwrap().layers[1];
    provider.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(55.0);
    let (dim, _) = sample(&p, step, 0.6);
    assert_ne!(dim, green);
    p.comp_mut(id).unwrap().layers[1].props.prop_mut("transform/opacity").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(70.0)), Keyframe::new(step, Value::Scalar(20.0))];
    assert_ne!(sample(&p, Tick::ZERO, 0.6).0, sample(&p, step, 0.6).0);
}
