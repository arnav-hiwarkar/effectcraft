//! [`Renderer::frame_key`]: after an edit, a frame whose picture changed has another key, and an
//! edit elsewhere in time leaves the other frames theirs.

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{AutoOrient, BitDepth, Comp, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, TrackMatte, build};
use effectcraft_time::{FrameRate, Tick};

use super::held::{FRAMES, position, scene};
use super::{add_effect_200, solid};
use crate::cache::FrameKeys;
use crate::{Image, NoFootage, RenderOpts, Renderer};

fn at(k: i64) -> Tick {
    FrameRate::FPS_30.tick_of(k)
}

fn frames(p: &Project, comp: ItemId) -> Vec<(Option<u128>, Image)> {
    let r = Renderer::new(p, &NoFootage, RenderOpts::default());
    let keys = FrameKeys::new(&r, comp);
    (0..FRAMES).map(|k| (r.frame_key(comp, at(k), &keys), r.comp_frame(comp, at(k)))).collect()
}

/// Edit `p`: the frames that keep their key, after checking that they keep their picture. `changes`:
/// the edit shows.
fn kept(p: &Project, comp: ItemId, what: &str, changes: bool, edit: impl FnOnce(&mut Project)) -> Vec<i64> {
    let before = frames(p, comp);
    let mut p = p.clone();
    edit(&mut p);
    let after = frames(&p, comp);
    let same: Vec<bool> = before.iter().zip(&after).map(|(a, b)| a.0.is_some() && a.0 == b.0).collect();
    for (k, same) in same.iter().enumerate() {
        assert!(!same || before[k].1 == after[k].1, "{what}: frame {k} changed under its key");
    }
    assert_eq!(before.iter().zip(&after).any(|(a, b)| a.1 != b.1), changes, "{what}: does the edit show?");
    (0..FRAMES).filter(|k| same[*k as usize]).collect()
}

fn layer(p: &mut Project, comp: ItemId, i: usize) -> &mut Layer {
    &mut p.comp_mut(comp).unwrap().layers[i]
}

fn prop<'a>(p: &'a mut Project, comp: ItemId, i: usize, path: &str) -> &'a mut effectcraft_project::Property {
    layer(p, comp, i).props.prop_mut(path).unwrap()
}

/// The sliding square (layer 0) over a still one, and a square that is on for frames 10 to 14.
fn stack(edit: impl FnOnce(&mut Project, &mut Comp)) -> (Project, ItemId) {
    scene(|p, comp, _| {
        let mut late = solid(p, comp, [0.9, 0.2, 0.1], 50, 50);
        (late.in_point, late.out_point) = (at(10), at(15));
        let back = solid(p, comp, [0.3, 0.3, 0.4], 160, 80);
        comp.layers.extend([late, back]);
        edit(p, comp);
    })
}

#[test]
fn an_edit_that_shows_changes_the_keys_of_the_frames_it_shows_in() {
    let (p, cid) = stack(|_, _| {});
    let all: &[(&str, &dyn Fn(&mut Project))] = &[
        ("a still layer's place", &|p| prop(p, cid, 2, "transform/position").value = Value::Vec3([90.0, 40.0, 0.0])),
        ("a still layer's opacity", &|p| prop(p, cid, 2, "transform/opacity").value = Value::Scalar(40.0)),
        ("a solid's colour", &|p| {
            let LayerSource::Solid { item } = layer(p, cid, 2).source else { panic!() };
            let ItemKind::Solid(s) = &mut p.items.get_mut(&item).unwrap().kind else { panic!() };
            s.color = [0.0, 1.0, 0.0];
        }),
        ("a blend mode", &|p| layer(p, cid, 0).blend_mode = BlendMode::Difference),
        ("a hidden layer", &|p| layer(p, cid, 2).switches.video = false),
        ("a soloed layer", &|p| layer(p, cid, 2).switches.solo = true),
        ("the stacking order", &|p| p.comp_mut(cid).unwrap().layers.swap(0, 2)),
        ("a deleted layer", &|p| drop(p.comp_mut(cid).unwrap().layers.remove(2))),
        ("a parent", &|p| {
            let id = layer(p, cid, 0).id;
            layer(p, cid, 2).parent = Some(id);
        }),
        ("a track matte", &|p| {
            let id = layer(p, cid, 0).id;
            layer(p, cid, 2).track_matte = Some(TrackMatte { layer: id, kind: MatteKind::Alpha });
        }),
        ("an adjustment layer", &|p| {
            let comp = p.comp(cid).unwrap().clone();
            let mut grade = solid(p, &comp, [1.0; 3], 200, 100);
            grade.switches.adjustment = true;
            add_effect_200(p, &mut grade, "ec.color.brightnesscontrast", &[("brightness", Value::Scalar(30.0))]);
            p.comp_mut(cid).unwrap().layers.insert(0, grade);
        }),
        ("the comp's size", &|p| p.comp_mut(cid).unwrap().width = 190),
        ("the project's depth", &|p| p.settings.bit_depth = BitDepth::Bpc8),
    ];
    for (what, edit) in all {
        let kept = kept(&p, cid, what, true, edit);
        assert!(kept.len() < FRAMES as usize, "{what}: {kept:?}");
    }
}

#[test]
fn an_edit_elsewhere_in_time_keeps_a_frames_key() {
    let (p, cid) = stack(|_, _| {});
    // The move over frames 20 to 25 ends elsewhere.
    let rest = kept(&p, cid, "a later keyframe", true, |p| {
        prop(p, cid, 0, "transform/position").keys[3].value = Value::Vec3([140.0, 80.0, 0.0]);
    });
    assert_eq!(rest, (0..=20).collect::<Vec<_>>());
    // A layer that is on for a moment.
    let away: Vec<i64> = (0..10).chain(15..FRAMES).collect();
    let short = |what, edit: &dyn Fn(&mut Project)| assert_eq!(kept(&p, cid, what, true, edit), away, "{what}");
    short("a short layer's place", &|p| prop(p, cid, 1, "transform/position").value = Value::Vec3([20.0, 20.0, 0.0]));
    short("a short layer deleted", &|p| drop(p.comp_mut(cid).unwrap().layers.remove(1)));
    short("a short layer added", &|p| {
        let comp = p.comp(cid).unwrap().clone();
        let mut l = solid(p, &comp, [1.0, 1.0, 0.0], 30, 30);
        (l.in_point, l.out_point) = (at(10), at(15));
        p.comp_mut(cid).unwrap().layers.insert(0, l);
    });
    // One that shows nowhere.
    let all: Vec<i64> = (0..FRAMES).collect();
    let work_area = |p: &mut Project| p.comp_mut(cid).unwrap().work_area = (at(3), at(9));
    assert_eq!(kept(&p, cid, "the work area", false, work_area), all);

    // The same in a nested comp, which another layer holds beside it.
    let mut p = p;
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let nest = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: cid }, (200, 100), None);
    let still = solid(&mut p, &outer, [0.1, 0.1, 0.5], 200, 20);
    outer.layers.extend([still, nest]);
    let top = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    let nested = kept(&p, top, "a short layer in a nested comp", true, |p| prop(p, cid, 1, "transform/opacity").value = Value::Scalar(20.0));
    assert_eq!(nested, away);
}

/// A frame that shows more than the values at its own time: an edit at another time changes it.
#[test]
fn an_edit_at_a_time_a_frame_looks_at_changes_its_key() {
    let blurred = |p: &mut Project, comp: &mut Comp| {
        let mut l = solid(p, comp, [0.9, 0.9, 0.1], 20, 20);
        l.switches.motion_blur = true;
        comp.enable_motion_blur = true;
        position(&mut l, &[(at(0), 20.0), (at(10), 100.0), (at(11), 180.0)]);
        comp.layers.insert(0, l);
    };
    let along = |p: &mut Project, comp: &mut Comp| {
        let mut l = solid(p, comp, [0.9, 0.9, 0.1], 40, 10);
        l.auto_orient = AutoOrient::AlongPath;
        position(&mut l, &[(at(0), 20.0), (at(10), 100.0), (at(20), 180.0)]);
        comp.layers.insert(0, l);
    };
    let with = |id: &'static str, vals: &'static [(&'static str, f64)]| {
        move |p: &mut Project, comp: &mut Comp| {
            let mut l = solid(p, comp, [0.9, 0.9, 0.1], 20, 20);
            position(&mut l, &[(at(0), 20.0), (at(10), 100.0), (at(20), 180.0)]);
            let vals: Vec<(&str, Value)> = vals.iter().map(|(k, v)| (*k, Value::Scalar(*v))).collect();
            add_effect_200(p, &mut l, id, &vals);
            comp.layers.insert(0, l);
        }
    };
    let echo = with("ec.time.echo", &[("echoTime", -0.1), ("numberOfEchoes", 2.0)]);
    let scenes: [(&str, &dyn Fn(&mut Project, &mut Comp)); 3] = [("motion blur", &blurred), ("along a path", &along), ("an echo", &echo)];
    for (what, edit) in scenes {
        let (p, cid) = stack(|p, comp| edit(p, comp));
        // (layer 0 is the sliding square, layer 1 the one above: `scene` puts the square on top)
        for key in 0..3 {
            kept(&p, cid, what, true, |p| {
                let k = &mut prop(p, cid, 1, "transform/position").keys[key];
                k.value = Value::Vec3([60.0, 90.0, 0.0]);
            });
        }
    }
}

/// Color Stabilizer corrects every frame by one reference frame.
#[test]
fn an_edit_at_a_fixed_reference_time_changes_every_key() {
    let (p, cid) = stack(|p, comp| {
        let mut l = solid(p, comp, [0.9, 0.9, 0.1], 100, 100);
        add_effect_200(p, &mut l, "ec.color.brightnesscontrast", &[]);
        let ends = [(0, 0.0), (1, 40.0)].map(|(k, v)| Keyframe::new(at(k), Value::Scalar(v)));
        l.props.prop_mut("effects/#1/brightness").unwrap().keys = ends.to_vec();
        add_effect_200(p, &mut l, "ec.color.colorstabilizer", &[("referenceFrame", Value::Scalar(0.0))]);
        comp.layers.insert(0, l);
    });
    let kept = kept(&p, cid, "the reference frame", true, |p| prop(p, cid, 1, "effects/#1/brightness").keys[0].value = Value::Scalar(-60.0));
    assert!(kept.is_empty(), "{kept:?}");
}

/// A camera or a light that is off still changes how 3D layers are drawn.
#[test]
fn a_camera_that_is_off_counts() {
    let (p, cid) = stack(|_, comp| comp.layers.iter_mut().for_each(|l| l.switches.three_d = true));
    let before = frames(&p, cid);
    let mut p = p;
    let comp = p.comp(cid).unwrap().clone();
    let mut cam = build::layer(&mut p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
    (cam.in_point, cam.out_point) = (at(40), at(50));
    p.comp_mut(cid).unwrap().layers.push(cam);
    assert!(before.iter().zip(frames(&p, cid)).all(|(a, b)| a.0 != b.0));
}

/// What draws a plug-in's effect in the next session is not known.
#[test]
fn a_foreign_effect_has_no_key() {
    let (p, cid) = stack(|p, comp| {
        let mut l = solid(p, comp, [0.9, 0.9, 0.1], 20, 20);
        add_effect_200(p, &mut l, "ec.color.tint", &[]);
        let fx = l.props.sub_mut("effects").unwrap();
        let effectcraft_project::Node::Group(g) = &mut fx.children[0] else { panic!() };
        g.kind = effectcraft_project::GroupKind::Effect { effect: "org.example.glow".into() };
        comp.layers.push(l);
    });
    assert!(frames(&p, cid).iter().all(|f| f.0.is_none()));
}
