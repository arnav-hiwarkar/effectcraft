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

/// Compare each repeat hit with a fresh CPU picture, including hits from
/// unrelated earlier revisions. A key that ignores the sole edit must fail
/// on at least one frame of every revision, or the witness is ineffective.
#[test]
fn repeat_export_invalidates_static_spans_after_edits() {
    let mut p = Project::default();
    let rate = FrameRate::FPS_30;
    let mut comp = Comp::new(13, 9, rate, rate.tick_of(16));
    let item = p.add_item("Card", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 5, height: 3, pixel_aspect: 1.0 }));
    let card = build::layer(&mut p, &comp, "Card", LayerSource::Solid { item }, (5, 3), None);
    // Outside-span hits must replay a real background, not just empty frames.
    let blue = p.add_item("Blue", Label::Red, None, ItemKind::Solid(Solid { color: [0.0, 0.0, 1.0], width: 13, height: 9, pixel_aspect: 1.0 }));
    let background = build::layer(&mut p, &comp, "Background", LayerSource::Solid { item: blue }, (13, 9), None);
    comp.layers.extend([card, background]);
    let id = p.add_item("Cards", Label::Red, None, ItemKind::Comp(comp.into()));
    let mut history = HashMap::new();
    let mut outside = 0usize;
    let mut hits = 0;
    for start in 0..8 {
        for end in 8..16 {
            let card = &mut p.comp_mut(id).unwrap().layers[0];
            (card.in_point, card.out_point) = (rate.tick_of(start), rate.tick_of(end));
            let mut baseline = Vec::new();
            for edit in ["original", "colour", "opacity", "position", "extend", "undo"] {
                let mut revision = p.clone();
                let card = &mut revision.comp_mut(id).unwrap().layers[0];
                match edit {
                    "colour" => {
                        let ItemKind::Solid(s) = &mut revision.items.get_mut(&item).unwrap().kind else { panic!("expected a solid card") };
                        s.color = [0.0, 1.0, 0.0];
                    }
                    "opacity" => card.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(40.0),
                    "position" => card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([3.5, 4.5, 0.0]),
                    "extend" => card.out_point = rate.tick_of(end + 1),
                    _ => {}
                }
                let r = Renderer::new(&revision, &NoFootage, RenderOpts::default());
                let memo = FrameKeys::export_plan(&r, id, 16, false);
                let spans = FrameKeys::export_plan(&r, id, 16, true);
                assert!(spans.solid_spans);
                assert!(memo.activity.is_some());
                let walk = FrameKeys::new(&r, id);
                let mut caught = false;
                // Seek across both boundaries before filling the gaps.
                for (slot, frame) in (0..16).step_by(2).chain((0..16).rev().step_by(2)).enumerate() {
                    let time = rate.tick_of(frame);
                    let key = r.frame_key(id, time, &memo).unwrap();
                    assert_eq!(Some(key), r.frame_key(id, time, &walk));
                    let cold = r.comp_frame(id, time);
                    let span_key = r.frame_key(id, time, &spans).unwrap();
                    assert!(*history.entry(span_key).or_insert_with(|| cold.clone()) == cold, "{start}..{end} {edit} stale span hit {frame}");
                    let picture = history.entry(key).or_insert_with(|| cold.clone());
                    assert!(*picture == cold, "{start}..{end} {edit} stale frame {frame}");
                    if edit == "original" {
                        baseline.push((key, span_key));
                    } else if edit == "undo" {
                        assert_eq!((key, span_key), baseline[slot]);
                    } else {
                        // Negative control: replay as though this edit were omitted.
                        let changed = history[&baseline[slot].0] != cold;
                        caught |= changed;
                        assert_eq!(span_key != baseline[slot].1, changed, "{start}..{end} {edit} frame {frame}");
                        if frame < start || frame >= end + i64::from(edit == "extend") {
                            outside += 1;
                            hits += usize::from(key == baseline[slot].0);
                        }
                    }
                }
                assert!(matches!(edit, "original" | "undo") || caught, "{start}..{end} invisible {edit}");
            }
        }
    }
    eprintln!("repeat export outside-span hits {hits}/{outside}");
    assert!(outside > 0 && hits * 100 >= outside * 98);
}

#[test]
fn solid_repeats_follow_sampled_activity_across_subframe_trims() {
    let (mut p, outer, id) = nested();
    let rate = FrameRate::FPS_30;
    let mut seed = 0x5eed_u32;
    let mut history = HashMap::new();
    for _ in 0..256 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let start = rate.tick_of(i64::from(seed % 8));
        let end = rate.tick_of(8 + i64::from((seed >> 8) % 8));
        let mut previous: Option<(Vec<u128>, [u128; 2])> = None;
        // Neither trim crosses a progressive sample. Probe the single ticks
        // too, as a different sampling schedule must still see the change.
        for offset in [0, 1 + i64::from(seed) % (rate.tick_of(1).0 - 1)] {
            let layer = &mut p.comp_mut(id).unwrap().layers[0];
            (layer.in_point, layer.out_point) = (Tick(start.0 - offset), Tick(end.0 - offset));
            let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let keys = FrameKeys::export_plan(&r, id, 16, true);
            assert!(keys.solid_spans);
            let mut sample = |t| {
                let key = r.frame_key(id, t, &keys).unwrap();
                let fresh = r.comp_frame(id, t);
                assert!(*history.entry(key).or_insert_with(|| fresh.clone()) == fresh, "seed {seed} at {t:?}");
                key
            };
            let sequence: Vec<_> = (0..16).map(|i| r.frame_key(id, rate.tick_of(i), &keys).unwrap()).collect();
            let edges = [sample(Tick(start.0 - 1)), sample(Tick(end.0 - 1))];
            if let Some((prior, boundaries)) = previous {
                assert_eq!(sequence, prior);
                assert_ne!(edges[0], boundaries[0]);
                assert_ne!(edges[1], boundaries[1]);
            }
            previous = Some((sequence, edges));
        }
    }
    let tint = effect(&mut p, "ec.color.tint");
    p.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(tint.into());
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    for comp in [id, outer] {
        let keys = FrameKeys::export_plan(&r, comp, 16, true);
        assert!(!keys.solid_spans);
        assert_eq!(r.frame_key(comp, Tick::ZERO, &keys), r.frame_key(comp, Tick::ZERO, &FrameKeys::new(&r, comp)));
    }
}

/// Two translucent solids make both stack order and either edge observable.
/// Retain pictures across the entire run, including undo into old revisions.
#[test]
fn repeat_solid_edits_preserve_only_matching_overlap_pictures() {
    let (mut base, _, id) = nested();
    let comp = base.comp(id).unwrap().clone();
    let item = base.add_item("Green", Label::Red, None, ItemKind::Solid(Solid { color: [0.0, 1.0, 0.0], width: 40, height: 40, pixel_aspect: 1.0 }));
    let green = build::layer(&mut base, &comp, "Green", LayerSource::Solid { item }, (40, 40), None);
    base.comp_mut(id).unwrap().layers.push(green);
    let mut history = HashMap::new();
    let (mut equal, mut retained, mut ordinary) = (0usize, 0usize, 0usize);
    let mut seed = 54_u32;
    let rate = FrameRate::FPS_30;
    for case in 0..64 {
        for layer in &mut base.comp_mut(id).unwrap().layers {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            layer.in_point = rate.tick_of(i64::from(seed % 7));
            layer.out_point = rate.tick_of(9 + i64::from((seed >> 8) % 7));
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(30.0 + f64::from(seed % 41));
        }
        let mut revision = base.clone();
        let mut original = Vec::new();
        let mut previous = Vec::new();
        for edit in ["seed", "trim front", "trim back", "swap", "cross", "fade", "undo"] {
            let layers = &mut revision.comp_mut(id).unwrap().layers;
            match edit {
                "trim front" => layers[0].in_point.0 -= 1,
                "trim back" => layers[1].out_point.0 -= 1,
                "swap" => layers.swap(0, 1),
                "cross" if case % 2 == 0 => layers[0].out_point.0 += 2,
                "cross" => layers[1].in_point.0 += 2,
                "fade" => layers[case % 2].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(15.0),
                "undo" => revision = base.clone(),
                _ => {}
            }
            let r = Renderer::new(&revision, &NoFootage, RenderOpts::default());
            let keys = FrameKeys::export_plan(&r, id, 16, true);
            assert!(keys.solid_spans);
            let default_keys = FrameKeys::export_plan(&r, id, 16, false);
            let mut current = Vec::new();
            let mut changed = 0;
            for slot in 0..16 {
                let t = rate.tick_of(((slot * 7 + case) % 16) as i64);
                let key = r.frame_key(id, t, &keys).unwrap();
                let default_key = r.frame_key(id, t, &default_keys).unwrap();
                let cold = r.comp_frame(id, t);
                assert!(*history.entry(key).or_insert_with(|| cold.clone()) == cold, "stale hit {case} {edit} {t:?}");
                if let Some(&(old, prior_default)) = previous.get(slot) {
                    // Replaying the preceding revision must expose each visible edit.
                    if history[&old] == cold {
                        equal += 1;
                        retained += usize::from(old == key);
                        ordinary += usize::from(prior_default == default_key);
                    } else {
                        changed += 1;
                    }
                }
                current.push((key, default_key));
            }
            match edit {
                "seed" => original = current.clone(),
                "trim front" | "trim back" => assert!(current.iter().zip(&previous).all(|(a, b)| a.0 == b.0), "lost replay {case} {edit}"),
                "undo" => {
                    assert!(changed > 0, "invisible undo {case}");
                    assert_eq!(current, original);
                }
                "cross" => assert_eq!(changed, 1, "case {case}"),
                _ => assert!(changed > 0, "invisible edit {case} {edit}"),
            }
            previous = current;
        }
    }
    eprintln!("repeat overlap unchanged pictures {equal}, retained {retained}, ordinary {ordinary}");
    assert!(equal > 0 && retained * 100 >= equal * 98);
}

#[test]
fn export_keys_keep_a_single_tick_flash_between_identical_holds() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut p, outer, inner) = nested();
    let layer = &mut p.comp_mut(inner).unwrap().layers[0];
    (layer.in_point, layer.out_point) = (Tick(83), Tick(84));
    let partial = AtomicBool::new(false);
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.partial = Some(&partial);
    let memo = FrameKeys::export_plan(&r, inner, 240, false);
    let ordinary = FrameKeys::new(&r, inner);
    // Visit both sides of the flash before sampling the flash itself.
    for i in (0..240).step_by(2).chain((0..240).rev().step_by(2)) {
        let tick = Tick(i);
        assert_eq!(r.frame_key(inner, tick, &memo), r.frame_key(inner, tick, &ordinary));
    }
    let before = r.frame_key(inner, Tick(82), &memo).unwrap();
    assert_ne!(before, r.frame_key(inner, Tick(83), &memo).unwrap());
    assert_eq!(Some(before), r.frame_key(inner, Tick(84), &memo));
    let walks = memo.activity.as_ref().unwrap().slots.iter().filter(|s| s.get().is_some()).count();
    assert!(walks * 10 < 240);
    assert!(FrameKeys::for_export(&r, outer, 240).activity.is_none());
    partial.store(true, Ordering::Relaxed);
    assert!(r.frame_key(inner, Tick(83), &memo).is_none());
}

#[test]
fn export_keys_cannot_fold_animated_properties_or_a_reachable_shutter() {
    let (mut p, _, id) = nested();
    let layer = &mut p.comp_mut(id).unwrap().layers[0];
    let rate = FrameRate::FPS_30;
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        vec![effectcraft_project::Keyframe::new(Tick::ZERO, Value::Scalar(20.0)), effectcraft_project::Keyframe::new(rate.tick_of(9), Value::Scalar(90.0))];
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let keys = FrameKeys::for_export(&r, id, 30);
    assert_ne!(r.frame_key(id, Tick::ZERO, &keys), r.frame_key(id, rate.tick_of(6), &keys));
    let layer = &mut p.comp_mut(id).unwrap().layers[0];
    layer.props.prop_mut("transform/opacity").unwrap().keys.clear();
    layer.switches.motion_blur = true;
    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    assert!(FrameKeys::for_export(&r, id, 30).activity.is_none());
}

#[test]
fn a_hidden_layer_renumbers_the_object_selected_by_an_id_matte() {
    let (mut p, outer, inner) = nested();
    p.comp_mut(inner).unwrap().layers[0].switches.three_d = true;
    let mut matte = effect(&mut p, "ec.3d.idmatte");
    matte.prop_mut("idSelection").unwrap().value = Value::Scalar(1.0);
    p.comp_mut(outer).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(matte.into());
    let before = frame(&p, outer, Tick::ZERO);

    let preview = |p: &Project, id| crate::disk_cache::frame_key(comp_content_key(p, id), 0, 1000, 0);
    let matte_key = preview(&p, outer);
    let plain_key = preview(&p, inner);
    let original = p.clone();

    // Reuse the same solid item. Only the layer stack changes.
    let comp = p.comp(inner).unwrap().clone();
    let mut hidden = build::layer(&mut p, &comp, "Hidden", comp.layers[0].source.clone(), (40, 40), None);
    hidden.switches.video = false;
    hidden.in_point = FrameRate::FPS_30.tick_of(1);
    p.comp_mut(inner).unwrap().layers.insert(0, hidden);
    let after = frame(&p, outer, Tick::ZERO);
    assert_ne!(before.1, after.1, "the matte must change the rendered picture");
    assert_ne!(before.0, after.0);
    assert_ne!(preview(&p, outer), matte_key, "the old viewer frame would show the wrong object");
    assert_eq!(preview(&p, inner), plain_key, "the source alone draws no hidden pixels");
    let heard = p.heard_layers().union(&original.heard_layers());
    assert_eq!(p.dirty_spans(&original, inner, &heard, false), Some(vec![]));
    for (old, new) in [(&original, &p), (&p, &original)] {
        let spans = new.dirty_spans(old, outer, &heard, false);
        assert!(spans.is_none_or(|ranges| ranges.iter().any(|&(a, b)| a <= Tick::ZERO && b >= Tick::ZERO)), "stale matte carried through edit");
    }
    p.comp_mut(inner).unwrap().layers.remove(0);
    assert_eq!(preview(&p, outer), matte_key);
    assert_eq!(key(&p, outer), Some(before.0));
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

fn shared_pair(p: &mut Project, item: ItemId) -> ItemId {
    let mut c = Comp::new(80, 60, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    for _ in 0..2 {
        let l = build::layer(p, &c, "Copy", LayerSource::Comp { item }, (80, 60), Some(c.duration));
        c.layers.push(l);
    }
    p.add_item("Pair", Label::Red, None, ItemKind::Comp(c.into()))
}

#[test]
fn shared_walk_keeps_local_times_and_edits_distinct() {
    let (mut p, _, leaf) = nested();
    let pair = shared_pair(&mut p, leaf);
    let root = shared_pair(&mut p, pair);
    let cut = FrameRate::FPS_30.tick_of(4);
    p.comp_mut(leaf).unwrap().layers[0].out_point = cut;
    p.comp_mut(root).unwrap().layers[1].start_time = Tick(1);
    let mut pictures = HashMap::new();
    for end in [cut, cut + Tick(1), cut] {
        p.comp_mut(leaf).unwrap().layers[0].out_point = end;
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let plain = FrameKeys::new(&r, root);
        let mut shared = FrameKeys::new(&r, root);
        shared.dag_memo = true;
        for t in [cut + Tick(1), cut - Tick(1), cut] {
            let key = r.frame_key(root, t, &shared).unwrap();
            assert_eq!(Some(key), r.frame_key(root, t, &plain));
            let image = r.comp_frame(root, t);
            if let Some(prior) = pictures.insert(key, image.clone()) {
                assert!(prior == image);
            }
        }
    }
    assert!(pictures.len() > 1);
}

#[test]
fn shared_walk_still_refuses_an_over_budget_graph() {
    let (mut p, _, mut root) = nested();
    // Each level doubles the previous cost and adds two layer visits.
    for depth in 1..=13 {
        root = shared_pair(&mut p, root);
        if depth >= 12 {
            let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let mut keys = FrameKeys::new(&r, root);
            let plain = r.frame_key(root, Tick::ZERO, &keys);
            keys.dag_memo = true;
            assert_eq!(r.frame_key(root, Tick::ZERO, &keys), plain);
            assert_eq!(plain.is_some(), depth == 12);
        }
    }
}
