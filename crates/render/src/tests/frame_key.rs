//! [`Renderer::frame_key`]: after an edit, a frame whose picture changed has another key, and an
//! edit elsewhere in time leaves the other frames theirs.

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{
    AutoOrient, BitDepth, Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, Marker, MatteKind, Project, TrackMatte, build,
};
use effectcraft_time::{FrameRate, Tick};

use super::held::{FRAMES, position, scene};
use super::{add_effect_200, solid};
use crate::cache::FrameKeys;
use crate::{FootageSource, Image, NoFootage, RenderOpts, Renderer};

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

/// Inserting time moves what follows: those frames show at a later time what they did, under the
/// same key, and the frames before stay as they are.
#[test]
fn inserting_time_moves_the_keys_of_what_follows() {
    /// Every time has its own grey.
    struct Ramp;
    impl FootageSource for Ramp {
        fn frame(&self, _: ItemId, f: &Footage, t: Tick) -> Option<std::sync::Arc<Image>> {
            let v = (t.seconds() * 0.8 + 0.1) as f32;
            let mut img = Image::new(f.width, f.height);
            img.data.fill([v, v, v, 1.0]);
            Some(img.into())
        }
    }
    const CUT: i64 = 10;
    const INSERTED: i64 = 5;
    let frames = |p: &Project, comp| -> Vec<(u128, Image)> {
        let r = Renderer::new(p, &Ramp, RenderOpts::default());
        let keys = FrameKeys::new(&r, comp);
        (0..FRAMES).map(|k| (r.frame_key(comp, at(k), &keys).unwrap(), r.comp_frame(comp, at(k)))).collect()
    };

    let (mut p, inner) = stack(|_, _| {});
    let mut comp = Comp::new(200, 100, FrameRate::FPS_30, at(FRAMES));
    let mut title = solid(&mut p, &comp, [0.4, 0.1, 0.1], 200, 100);
    title.out_point = at(CUT);
    let movie = Footage {
        path: "ramp.mp4".into(),
        kind: FootageKind::Video,
        has_video: true,
        width: 120,
        height: 60,
        pixel_aspect: 1.0,
        duration: at(FRAMES),
        frame_rate: comp.frame_rate,
        loop_count: 1,
        ..Default::default()
    };
    let item = p.add_item("Ramp", Label::Red, None, ItemKind::Footage(movie));
    let mut graded = build::layer(&mut p, &comp, "Ramp", LayerSource::Footage { item }, (120, 60), None);
    add_effect_200(&mut p, &mut graded, "ec.color.brightnesscontrast", &[("brightness", Value::Scalar(30.0))]);
    let nest = build::layer(&mut p, &comp, "Inner", LayerSource::Comp { item: inner }, (200, 100), None);
    comp.layers.extend([title, graded, nest]);
    for l in comp.layers.iter_mut().skip(1) {
        (l.start_time, l.in_point) = (at(CUT), at(CUT));
    }
    let cid = p.add_item("Edit", Label::Red, None, ItemKind::Comp(comp.into()));
    let before = frames(&p, cid);

    let comp = p.comp_mut(cid).unwrap();
    comp.duration += at(INSERTED);
    for l in comp.layers.iter_mut().skip(1) {
        l.start_time += at(INSERTED);
        l.in_point += at(INSERTED);
        l.out_point += at(INSERTED);
    }
    let after = frames(&p, cid);
    let (cut, inserted) = (CUT as usize, INSERTED as usize);
    assert!(before[..cut] == after[..cut], "the frames before the cut");
    assert!(before[cut..before.len() - inserted] == after[cut + inserted..], "the frames that moved");
    assert!(after[cut..cut + inserted].iter().all(|gap| before.iter().all(|b| b.0 != gap.0)), "the gap showed nowhere before");
}

/// A stretched comp with a protected region plays the rest at a speed that goes by its length.
#[test]
fn the_length_of_a_comp_with_a_protected_region_counts() {
    let (mut p, inner) = stack(|_, comp| {
        comp.markers.push(Marker { time: at(30), duration: at(15), protected: true, ..Default::default() });
    });
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(4.0));
    let mut nest = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner }, (200, 100), None);
    (nest.stretch, nest.out_point) = (200.0, outer.duration);
    outer.layers.push(nest);
    let top = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    kept(&p, top, "the nested comp's length", true, |p| p.comp_mut(inner).unwrap().duration += at(30));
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

/// A frame with motion in its shutter depends on the layers the shutter reaches, not on the rest of
/// the comp, and moves with them.
#[test]
fn a_moving_shutter_counts_only_what_it_reaches() {
    let (mut p, cid) = stack(|_, _| {});
    layer(&mut p, cid, 0).switches.motion_blur = true;
    let far: Vec<i64> = (0..=5).chain(20..FRAMES).collect();
    let rest = kept(&p, cid, "a short layer's place", true, |p| prop(p, cid, 1, "transform/position").value = Value::Vec3([20.0, 20.0, 0.0]));
    assert!(far.iter().all(|k| rest.contains(k)), "{rest:?}");

    // What does show in the shutter: the moving layer's own keyframes, its parent's, its matte.
    for key in 0..4 {
        kept(&p, cid, "a keyframe", true, |p| prop(p, cid, 0, "transform/position").keys[key].value = Value::Vec3([60.0, 90.0, 0.0]));
    }
    let short = layer(&mut p, cid, 1).id;
    let mut child = p.clone();
    layer(&mut child, cid, 0).parent = Some(short);
    position(layer(&mut child, cid, 1), &[(at(0), 25.0), (at(29), 60.0)]);
    let mut matted = p.clone();
    layer(&mut matted, cid, 0).track_matte = Some(TrackMatte { layer: short, kind: MatteKind::Alpha });
    (layer(&mut matted, cid, 1).in_point, layer(&mut matted, cid, 1).out_point) = (at(0), at(23));
    kept(&child, cid, "the parent's move", true, |p| prop(p, cid, 1, "transform/position").keys[1].value = Value::Vec3([90.0, 50.0, 0.0]));
    kept(&matted, cid, "the matte's end", true, |p| layer(p, cid, 1).out_point = at(22));
    kept(&matted, cid, "the matte's place", true, |p| prop(p, cid, 1, "transform/position").value = Value::Vec3([70.0, 50.0, 0.0]));

    let before = frames(&p, cid);
    let comp = p.comp_mut(cid).unwrap();
    comp.duration += at(4);
    for l in comp.layers.iter_mut().take(2) {
        l.start_time += at(4);
        l.in_point += at(4);
        l.out_point += at(4);
    }
    let after = frames(&p, cid);
    // (up to frame 3 the shutter reaches the start of the still layer, which stays)
    assert!(before[4..FRAMES as usize - 4] == after[8..], "the layers that moved over a still one");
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

/// What the frame's own values can't tell: what an expression reads, what draws a plug-in's effect
/// in the next session. A comp that holds such a layer in a nested one the
/// walk doesn't look into has no keys either.
#[test]
fn what_a_key_cannot_tell_has_none() {
    fn rename(l: &mut Layer, id: &str) {
        let fx = l.props.sub_mut("effects").unwrap();
        let effectcraft_project::Node::Group(g) = &mut fx.children[0] else { panic!() };
        g.kind = effectcraft_project::GroupKind::Effect { effect: id.into() };
    }
    let effect = |id: &'static str| {
        move |p: &mut Project, comp: &mut Comp| {
            let mut l = solid(p, comp, [0.9, 0.9, 0.1], 20, 20);
            add_effect_200(p, &mut l, "ec.color.tint", &[]);
            rename(&mut l, id);
            comp.layers.push(l);
        }
    };
    let expression = |_: &mut Project, comp: &mut Comp| {
        let text = "Math.random() * 100".into();
        comp.layers[0].props.prop_mut("transform/opacity").unwrap().expr = Some(effectcraft_project::Expression { text, enabled: true });
    };
    let twice = |_: &mut Project, comp: &mut Comp| comp.layers[1].id = comp.layers[0].id;
    let scenes: [(&str, &dyn Fn(&mut Project, &mut Comp)); 3] =
        [("a plug-in", &effect("org.example.glow")), ("an expression", &expression), ("an id used twice", &twice)];
    for (what, edit) in scenes {
        let (mut p, cid) = stack(|p, comp| edit(p, comp));
        assert!(frames(&p, cid).iter().all(|f| f.0.is_none()), "{what}");
        let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut nest = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: cid }, (200, 100), None);
        nest.switches.frame_blend = effectcraft_project::FrameBlend::FrameMix;
        outer.layers.push(nest);
        let top = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
        assert!(frames(&p, top).iter().all(|f| f.0.is_none()), "{what}, nested");
    }
}

/// The outline of a nested comp is drawn at times the comp doesn't cover.
#[test]
fn the_size_of_a_comp_past_its_end_counts() {
    let (mut p, cid) = stack(|_, _| {});
    p.comp_mut(cid).unwrap().duration = at(5);
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut nest = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: cid }, (200, 100), None);
    nest.switches.quality = effectcraft_project::Quality::Wireframe;
    nest.out_point = outer.duration;
    outer.layers.push(nest);
    let top = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    kept(&p, top, "the nested comp's size", true, |p| p.comp_mut(cid).unwrap().width = 90);
}

/// A face installed later can be nearer to the style a text asks for.
#[test]
fn a_nearer_font_changes_the_key() {
    use effectcraft_text::fonts::{FaceData, FaceInfo, FontSource, INTER_BOLD, INTER_REGULAR, add_source};
    struct Install(&'static str, u16, &'static [u8]);
    impl FontSource for Install {
        fn faces(&self) -> Vec<FaceInfo> {
            vec![FaceInfo {
                family: "Frame Key Test".into(),
                style: self.0.into(),
                weight: self.1,
                italic: false,
                index: 0,
                data: FaceData::Static(self.2),
                origin: "system",
                native_family: None,
                full_name: format!("Frame Key Test {}", self.0),
                postscript: None,
                variable: false,
                instances: vec![],
            }]
        }
    }
    add_source(&Install("Regular", 400, INTER_REGULAR));
    let (p, cid) = stack(|p, comp| {
        let mut l = build::layer(p, comp, "Text", LayerSource::Text, (200, 100), None);
        let doc = effectcraft_keyframe::TextDoc { text: "Hi".into(), font: "Frame Key Test".into(), style: "Bold".into(), ..Default::default() };
        l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
        comp.layers.insert(0, l);
    });
    let before = frames(&p, cid);
    assert_eq!(add_source(&Install("Bold", 700, INTER_BOLD)), 1);
    let after = frames(&p, cid);
    assert!(before.iter().zip(&after).all(|(a, b)| a.0.is_some() && a.0 != b.0));
}

mod dag;
