//! Layers nothing can be seen of are not drawn, and the frame is as with all of them drawn.

use super::*;
use crate::{NoFootage, RenderOpts, Renderer};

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
    inner.layers.push(solid(&mut p, &comp, [0.2, 0.9, 0.4], 40, 30));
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
            pos.keys = vec![
                Keyframe::new(Tick::ZERO, Value::Vec3([x - by, 50.0, 0.0])),
                Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([x + by, 50.0, 0.0])),
            ];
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
