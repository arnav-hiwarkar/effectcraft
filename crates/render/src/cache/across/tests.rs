use effectcraft_color::Label;
use effectcraft_project::{Expression, FrameBlend, LayerSource, Property, Quality, Solid, build};
use effectcraft_time::FrameRate;

use super::*;
use crate::{ExprHost, Image, NoFootage, RenderOpts};

fn nested() -> (Project, ItemId, ItemId) {
    let mut p = Project::default();
    let mut inner = Comp::new(80, 60, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let item = p.add_item("Red", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 40, height: 40, pixel_aspect: 1.0 }));
    let red = build::layer(&mut p, &inner, "Red", LayerSource::Solid { item }, (40, 40), None);
    inner.layers.push(red);
    let inner = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut outer = Comp::new(120, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner }, (80, 60), Some(outer.duration));
    outer.layers.push(pre);
    let outer = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    (p, outer, inner)
}

fn frame(p: &Project, comp: ItemId, t: Tick) -> (u128, Image) {
    let r = Renderer::new(p, &NoFootage, RenderOpts::default());
    let key = r.frame_key(comp, t, &FrameKeys::new(&r, comp)).unwrap();
    (key, r.comp_frame(comp, t))
}

fn effect(p: &mut Project, id: &str) -> PropGroup {
    let spec = effectcraft_effects::find(id).unwrap();
    effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [80.0, 60.0])
}

#[test]
fn a_hidden_layer_renumbers_the_object_selected_by_an_id_matte() {
    let (mut p, outer, inner) = nested();
    p.comp_mut(inner).unwrap().layers[0].switches.three_d = true;
    let mut matte = effect(&mut p, "ec.3d.idmatte");
    matte.prop_mut("idSelection").unwrap().value = Value::Scalar(1.0);
    p.comp_mut(outer).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(matte.into());
    let before = frame(&p, outer, Tick::ZERO);

    // Reuse the same solid item. Only the layer stack changes.
    let comp = p.comp(inner).unwrap().clone();
    let mut hidden = build::layer(&mut p, &comp, "Hidden", comp.layers[0].source.clone(), (40, 40), None);
    hidden.switches.video = false;
    hidden.in_point = FrameRate::FPS_30.tick_of(1);
    p.comp_mut(inner).unwrap().layers.insert(0, hidden);
    let after = frame(&p, outer, Tick::ZERO);
    assert_ne!(before.1, after.1, "the matte must change the rendered picture");
    assert_ne!(before.0, after.0);
}

#[test]
fn an_uncovered_precomp_still_sets_the_wireframe_bounds() {
    let (mut p, outer, inner) = nested();
    let t = Tick::from_seconds_f64(1.5);
    p.comp_mut(outer).unwrap().layers[0].switches.quality = Quality::Wireframe;
    assert!(!p.comp(inner).unwrap().covers(t));
    let before = frame(&p, outer, t);
    p.comp_mut(inner).unwrap().width /= 2;
    let after = frame(&p, outer, t);
    assert_ne!(before.1, after.1, "the outline must move");
    assert_ne!(before.0, after.0);
}

fn key(p: &Project, comp: ItemId) -> Option<u128> {
    let r = Renderer::new(p, &NoFootage, RenderOpts::default());
    r.frame_key(comp, Tick::ZERO, &FrameKeys::new(&r, comp))
}

#[test]
fn a_blended_precomp_cannot_hide_a_foreign_effect() {
    let (mut p, outer, inner) = nested();
    let top = p.comp_mut(outer).unwrap();
    top.enable_frame_blending = true;
    top.layers[0].switches.frame_blend = FrameBlend::FrameMix;
    assert!(key(&p, outer).is_some());
    let mut fx = effect(&mut p, "ec.color.tint");
    fx.kind = GroupKind::Effect { effect: "org.example.glow".into() };
    p.comp_mut(inner).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(fx.into());
    assert!(key(&p, outer).is_none());
}

#[test]
fn duplicate_layer_ids_cannot_share_a_memoized_part() {
    let (mut p, outer, inner) = nested();
    let comp = p.comp(inner).unwrap().clone();
    let second = build::layer(&mut p, &comp, "Second", comp.layers[0].source.clone(), (40, 40), None);
    p.comp_mut(inner).unwrap().layers.push(second);
    assert!(key(&p, outer).is_some());
    p.comp_mut(inner).unwrap().layers[1].id = comp.layers[0].id;
    assert!(key(&p, outer).is_none());
}

#[test]
fn an_expression_can_fail_after_key_planning() {
    struct Host(bool);
    impl ExprHost for Host {
        fn eval(&self, _: &EvalCtx, _: &Layer, _: &Property, _: &Value) -> Result<Value, String> {
            if self.0 { Ok(Value::Scalar(0.0)) } else { Err("timeout".into()) }
        }
    }

    let (mut p, outer, inner) = nested();
    let opacity = p.comp_mut(inner).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap();
    opacity.expr = Some(Expression { text: "0".into(), enabled: true });
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&Host(true));
    let planned = r.frame_key(outer, Tick::ZERO, &FrameKeys::new(&r, outer));
    let hidden = r.comp_frame(outer, Tick::ZERO);
    r.expr = Some(&Host(false));
    assert_ne!(hidden, r.comp_frame(outer, Tick::ZERO), "evaluation failure restores the underlying opacity");
    assert!(planned.is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_nested_file_parameter_requires_rechecking_the_planned_picture() {
    let (mut p, outer, inner) = nested();
    let tint = effect(&mut p, "ec.color.tint");
    p.comp_mut(inner).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(tint.into());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grade.cube");
    let mut lut = effect(&mut p, "ec.utility.applylut");
    lut.prop_mut("lut").unwrap().value = Value::Str(path.to_string_lossy().into_owned());
    let check = |p: &Project| {
        let r = Renderer::new(p, &NoFootage, RenderOpts::default());
        FrameKeys::new(&r, outer).stable_inputs()
    };
    assert!(check(&p));
    let other = p.comp(inner).unwrap().clone();
    let unrelated = p.add_item("Unrelated", Label::Red, None, ItemKind::Comp(other.into()));
    p.comp_mut(unrelated).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(lut.clone().into());
    assert!(check(&p));

    p.comp_mut(inner).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(lut.into());
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let plan = FrameKeys::new(&r, outer);
    assert!(!plan.stable_inputs());
    let planned = r.frame_key(outer, Tick::ZERO, &plan).unwrap();
    // Only the existence of this file matters to the address walk.
    std::fs::File::create(path).unwrap();
    assert_ne!(planned, r.frame_key(outer, Tick::ZERO, &plan).unwrap());
}
