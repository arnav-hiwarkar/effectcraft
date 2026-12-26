//! [`Renderer::held_key`]: frames with one key show one picture, and a hold has one key.

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{AutoOrient, Comp, ItemId, Layer, LayerSource, Project, build};
use effectcraft_raster::Pack;
use effectcraft_time::{FrameRate, Tick};

use super::{add_effect_200, setup, solid};
use crate::cache::{Damage, DrawnRects};
use crate::{NoFootage, RenderOpts, Renderer};

pub(super) const FRAMES: i64 = 30;

/// The frames' keys, after checking that equal keys mean equal pixels.
fn keys(p: &Project, comp: ItemId, what: &str) -> Vec<Option<u64>> {
    let r = Renderer::new(p, &NoFootage, RenderOpts::default());
    let times = (0..FRAMES).map(|k| FrameRate::FPS_30.tick_of(k));
    let frames: Vec<_> = times.map(|t| (r.held_key(comp, t), r.comp_frame(comp, t))).collect();
    for (k, w) in frames.windows(2).enumerate() {
        assert!(w[0].0.is_none() || w[0].0 != w[1].0 || w[0].1 == w[1].1, "{what}: frames {k} and {} differ under one key", k + 1);
    }
    assert!(frames.iter().any(|f| f.1 != frames[0].1), "{what}: nothing changes in the scene");
    frames.into_iter().map(|f| f.0).collect()
}

pub(super) fn position(l: &mut Layer, keys: &[(Tick, f64)]) {
    l.props.prop_mut("transform/position").unwrap().keys = keys.iter().map(|(t, x)| Keyframe::new(*t, Value::Vec3([*x, 50.0, 0.0]))).collect();
}

/// A square that moves over frames 0 to 5 and 20 to 25, holding between.
fn slide(p: &mut Project, comp: &Comp) -> Layer {
    let mut l = solid(p, comp, [0.2, 0.6, 0.9], 40, 40);
    let at = |k| FrameRate::FPS_30.tick_of(k);
    position(&mut l, &[(at(0), 30.0), (at(5), 100.0), (at(20), 100.0), (at(25), 170.0)]);
    l
}

pub(super) fn scene(edit: impl FnOnce(&mut Project, &mut Comp, &mut Layer)) -> (Project, ItemId) {
    let (mut p, cid, mut comp) = setup();
    let mut l = slide(&mut p, &comp);
    edit(&mut p, &mut comp, &mut l);
    comp.layers.insert(0, l);
    *p.comp_mut(cid).unwrap() = comp;
    (p, cid)
}

#[test]
fn a_hold_has_one_key_and_moving_frames_have_their_own() {
    let (p, cid) = scene(|_, _, _| {});
    let k = keys(&p, cid, "slide");
    assert!(k[5].is_some() && k[5..=20].iter().all(|x| *x == k[5]));
    assert!(k[..6].windows(2).all(|w| w[0] != w[1]));

    let (mut p, inner) = scene(|_, _, _| {});
    let outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Outer", effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(outer.clone().into()));
    let l = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner }, (200, 100), None);
    p.comp_mut(cid).unwrap().layers.push(l);
    let k = keys(&p, cid, "nested slide");
    assert!(k[5].is_some() && k[5..=20].iter().all(|x| *x == k[5]));
}

#[test]
fn a_viewer_device_does_not_split_the_start_of_a_software_hold() {
    let (mut project, id, comp) = setup();
    let at = |k| comp.frame_rate.tick_of(k);
    let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (comp.width, comp.height), None);
    let mut ids = build::Ids(&mut project.next_id);
    let rect = build::shape_rect(&mut ids, [60.0, 40.0], [0.0; 2], 0.0);
    let mut fill = build::shape_fill(&mut ids, [1.0; 4]);
    fill.prop_mut("opacity").unwrap().keys = vec![Keyframe::new(at(0), Value::Scalar(0.0)), Keyframe::new(at(1), Value::Scalar(100.0))];
    let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
    layer.props.sub_mut("contents").unwrap().children.push(group.into());
    project.comp_mut(id).unwrap().layers.push(layer);

    let device = super::ProbeAccel(false.into());
    let cache = crate::LayerCache::new(1 << 20);
    let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let pixels = |k| r.comp_frame(id, at(k)).data;
    assert_ne!(pixels(0), pixels(1));
    assert_eq!(pixels(1), pixels(2));
    let held = r.held_key(id, at(1)).unwrap();
    r.cache = Some(&cache);
    r.accel = Some(&device);
    assert_ne!(r.held_key(id, at(0)), Some(held));
    assert_eq!(r.held_key(id, at(1)), Some(held));
    assert_eq!(r.held_key(id, at(2)), Some(held));
    r.opts.backend = crate::Backend::Gpu;
    assert_ne!(r.held_key(id, at(1)), r.held_key(id, at(2)), "GPU layer reuse still depends on the preceding frame");
}

#[test]
fn motion_blur_counts_the_motion_its_shutter_sees() {
    let blur = |_: &mut Project, c: &mut Comp, l: &mut Layer| {
        c.enable_motion_blur = true;
        l.switches.motion_blur = true;
    };
    let (p, cid) = scene(blur);
    let k = keys(&p, cid, "blurred slide");
    assert!(k[10].is_some() && k[10] == k[14], "the middle of the hold is still");

    // A jump away and back within one shutter, between any even steps of it.
    let (p, cid) = scene(|p, c, l| {
        blur(p, c, l);
        let (at, frame) = (FrameRate::FPS_30.tick_of(10).0, FrameRate::FPS_30.tick_of(1).0);
        let hold = |t: i64, x: f64| Keyframe::new(Tick(t), Value::Vec3([x, 50.0, 0.0])).hold();
        let pos = l.props.prop_mut("transform/position").unwrap();
        pos.keys = vec![hold(0, 30.0), hold(at + frame / 60, 170.0), hold(at + frame / 9, 30.0)];
    });
    keys(&p, cid, "blurred blink");
}

#[test]
fn a_dense_shutter_hold_keeps_both_keys_and_splits_at_a_reversed_step() {
    use crate::cache::FrameKeys;

    let at = |k| FrameRate::FPS_30.tick_of(k);
    let (p, cid) = scene(|p, comp, marker| {
        comp.enable_motion_blur = true;
        marker.switches.motion_blur = true;
        marker.start_time = at(30);
        marker.stretch = -100.0;
        let step = |k, x| Keyframe::new(at(k), Value::Vec3([x, 50.0, 0.0])).hold();
        marker.props.prop_mut("transform/position").unwrap().keys = vec![step(0, 30.0), step(15, 170.0), step(30, 30.0)];
        // With the marker, 49 complete visits to this stack exceed the
        // walk budget. All layers are active for the persistent key too.
        for _ in 0..408 {
            let card = solid(p, comp, [0.1, 0.3, 0.5], 4, 4);
            comp.layers.push(card);
        }
    });
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let keys = FrameKeys::new(&r, cid);
    let read = |k| {
        let t = at(k);
        (r.held_key(cid, t).unwrap(), r.frame_key(cid, t, &keys).unwrap(), r.comp_frame(cid, t))
    };
    let before = read(8);
    assert_eq!(before, read(9));
    let after = read(22);
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
    assert_ne!(before.2, after.2);
    // A shutter that can see the jump cannot join either hold.
    let edge = r.held_key(cid, at(15)).unwrap();
    assert!(edge != before.0 && edge != after.0);

    let probe = super::ProbeAccel(Default::default());
    let cache = crate::LayerCache::new(1 << 20);
    let queued = Renderer { accel: Some(&probe), cache: Some(&cache), ..r };
    assert_eq!(queued.held_key(cid, at(8)).unwrap(), queued.held_key(cid, at(9)).unwrap());
}

#[test]
fn a_cached_layer_can_change_its_static_status_before_the_shutter_reaches_a_key() {
    use effectcraft_keyframe::ShapePath;
    use effectcraft_project::{GroupKind, MaskMode, MaskMotionBlur};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    let (p, cid) = scene(|p, comp, layer| {
        comp.enable_motion_blur = true;
        layer.switches.motion_blur = true;
        layer.props.prop_mut("transform/position").unwrap().keys.clear();
        let path = ShapePath::rect([20.0, 20.0], 10.0, 10.0);
        let mut mask = build::mask(&mut build::Ids(&mut p.next_id), "Mask", path, MaskMode::Add, [255, 0, 0]);
        let GroupKind::Mask { motion_blur, .. } = &mut mask.kind else { panic!() };
        *motion_blur = MaskMotionBlur::Off;
        let end = Tick((at(6).0 + at(7).0) / 2);
        mask.get_mut("opacity").unwrap().keys = vec![Keyframe::new(at(0), Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(100.0))];
        layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    });
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let probe = super::ProbeAccel(Default::default());
    let cache = crate::LayerCache::new(1 << 20);
    r.cache = Some(&cache);
    assert_eq!(r.held_key(cid, at(10)).unwrap(), r.held_key(cid, at(11)).unwrap());
    r.accel = Some(&probe);
    // Frame 10's earliest probe at 7 compares against 6, still on the
    // ramp. Frame 11's earliest comparison is 8 against 7, both held.
    assert_ne!(r.held_key(cid, at(10)).unwrap(), r.held_key(cid, at(11)).unwrap());
}

#[test]
fn a_layer_along_its_path_turns_before_it_moves() {
    let (p, cid) = scene(|_, _, l| l.auto_orient = AutoOrient::AlongPath);
    keys(&p, cid, "along path");
}

/// These read the clock only with settings away from their defaults, which the effects' own
/// check of the list renders with.
#[test]
fn effects_that_read_the_clock_do_not_hold() {
    let on = |v: f64| Value::Scalar(v);
    for (id, vals) in [
        ("ec.distort.ccripplepulse", vec![("pulseLevel", on(100.0)), ("amplitude", on(100.0))]),
        ("ec.noise.matchgrain", vec![]),
        ("ec.noise.noise", vec![("amount", on(50.0))]),
    ] {
        let (p, cid) = scene(|p, _, l| add_effect_200(p, l, id, &vals));
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let at = |k| r.held_key(cid, FrameRate::FPS_30.tick_of(k));
        assert_ne!(at(10), at(11), "{id}");
    }
}

/// The part [`Renderer::damage`] finds, drawn alone, over the frame before is the frame drawn whole.
#[test]
fn frames_patched_from_the_frame_before_match_frames_drawn_whole() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};
    let busy = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        l.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(20.0);
        let mut child = solid(p, comp, [0.9, 0.5, 0.1], 20, 20);
        child.parent = Some(l.id);
        let mut screen = solid(p, comp, [0.3, 0.3, 0.7], 90, 60);
        screen.blend_mode = BlendMode::Screen;
        screen.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(7.0);
        let mut matted = solid(p, comp, [0.1, 0.9, 0.2], 200, 30);
        matted.track_matte = Some(TrackMatte { layer: l.id, kind: MatteKind::Alpha });
        let mut late = solid(p, comp, [0.6, 0.1, 0.5], 60, 60);
        late.blend_mode = BlendMode::Dissolve;
        late.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(60.0);
        late.in_point = FrameRate::FPS_30.tick_of(12);
        late.out_point = FrameRate::FPS_30.tick_of(18);
        let mut grade = solid(p, comp, [1.0; 3], 200, 100);
        grade.switches.adjustment = true;
        add_effect_200(p, &mut grade, "ec.color.brightnesscontrast", &[("brightness", Value::Scalar(20.0))]);
        let still = solid(p, comp, [0.4, 0.4, 0.4], 200, 100);
        comp.layers.extend([child, grade, matted, late, screen, still]);
    };
    let blur = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        busy(p, comp, l);
        comp.enable_motion_blur = true;
        l.switches.motion_blur = true;
        // (a blurred layer that others hang on is not followed)
        comp.layers.iter_mut().for_each(|l| (l.track_matte, l.parent) = (None, None));
    };
    let shadow = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        busy(p, comp, l);
        add_effect_200(p, l, "ec.perspective.dropshadow", &[("softness", Value::Scalar(9.0))]);
    };
    type Edit<'e> = &'e dyn Fn(&mut Project, &mut Comp, &mut Layer);
    // A 2D child of a 3D null that turns to the moving camera.
    let turned = |p: &mut Project, comp: &mut Comp, _: &mut Layer| {
        let mut cam = build::layer(p, comp, "Camera", LayerSource::Camera, (200, 100), None);
        let at = |k| FrameRate::FPS_30.tick_of(k);
        cam.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(at(0), Value::Vec3([-200.0, 50.0, -300.0])), Keyframe::new(at(29), Value::Vec3([500.0, 50.0, -300.0]))];
        let mut null = build::layer(p, comp, "Null", LayerSource::Null, (100, 100), None);
        null.switches.three_d = true;
        null.auto_orient = AutoOrient::TowardsCamera;
        let mut child = solid(p, comp, [0.9, 0.5, 0.1], 30, 30);
        child.parent = Some(null.id);
        child.props.prop_mut("transform/position").unwrap().value = Value::Vec3([70.0, 40.0, 0.0]);
        comp.layers.extend([cam, null, child]);
    };
    // A small precomp that grows and, for a moment inside one shutter, is far away.
    let jump = |p: &mut Project, comp: &mut Comp, _: &mut Layer| {
        let mut inner = Comp::new(10, 10, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        inner.layers.push(solid(p, comp, [0.2, 0.9, 0.4], 10, 10));
        let item = p.add_item("Small", effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(inner.into()));
        let mut pre = build::layer(p, comp, "Small", LayerSource::Comp { item }, (10, 10), None);
        pre.switches.motion_blur = true;
        let frame = FrameRate::FPS_30.tick_of(1).0 as f64;
        let near = |f: f64, x: f64| Keyframe::new(Tick(((12.0 + f) * frame) as i64), Value::Vec3([x, 30.0, 0.0]));
        pre.props.prop_mut("transform/position").unwrap().keys = vec![near(0.48, 40.0), near(0.49, 140.0), near(0.51, 140.0), near(0.52, 40.0)];
        pre.props.prop_mut("transform/scale").unwrap().keys =
            [(0.0, 100.0), (1.0, 134.0)].map(|(f, v)| Keyframe::new(Tick(((12.0 + f) * frame) as i64), Value::Vec3([v, v, 100.0]))).to_vec();
        comp.enable_motion_blur = true;
        comp.shutter_angle = 360.0;
        comp.shutter_phase = 0.0;
        comp.motion_blur_samples = 2;
        comp.layers.push(pre);
    };
    // The same busy layers in a precomp shifted by whole pixels, with others above and below, one
    // of them a precomp that blurs what is under its adjustment layer.
    let inside = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        busy(p, &mut inner, l);
        inner.layers.insert(0, l.clone());
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(0.0);
        let mut soft = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let mut blurs = solid(p, &soft, [1.0; 3], 200, 100);
        blurs.switches.adjustment = true;
        add_effect_200(p, &mut blurs, "ec.blur.gaussian", &[("blurriness", Value::Scalar(12.0))]);
        let dot = solid(p, &soft, [0.9, 0.8, 0.1], 30, 90);
        soft.layers.extend([blurs, dot]);
        for (name, c, x) in [("Soft", soft, 60.0), ("Busy", inner, 113.0)] {
            let item = p.add_item(name, effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(c.into()));
            let mut pre = build::layer(p, comp, name, LayerSource::Comp { item }, (200, 100), None);
            pre.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 57.0, 0.0]);
            comp.layers.push(pre);
        }
    };
    // A precomp beside the frame, with motion under its adjustment layer.
    let beside = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        busy(p, &mut inner, l);
        inner.layers.push(l.clone());
        let item = p.add_item("Beside", effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(inner.into()));
        let mut pre = build::layer(p, comp, "Beside", LayerSource::Comp { item }, (200, 100), None);
        pre.props.prop_mut("transform/position").unwrap().value = Value::Vec3([400.0, 50.0, 0.0]);
        comp.layers.push(pre);
    };
    let scenes =
        [("beside", &beside as Edit), ("plain", &busy), ("blurred", &blur), ("shadow", &shadow), ("turned", &turned), ("jump", &jump), ("inside", &inside)];
    for (what, edit) in scenes {
        for (depth, linear) in [(BitDepth::Bpc8, false), (BitDepth::Bpc16, false), (BitDepth::Bpc32, false), (BitDepth::Bpc32, true)] {
            let (mut p, cid) = scene(|p, c, l| edit(p, c, l));
            p.settings.bit_depth = depth;
            p.settings.blend_linear = linear;
            let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let rects = DrawnRects::default();
            let at = |k| FrameRate::FPS_30.tick_of(k);
            let mut last = r.comp_frame(cid, at(0));
            let mut parts = 0;
            for k in 1..FRAMES {
                let whole = r.comp_frame(cid, at(k));
                match r.damage(cid, at(k - 1), at(k), &rects) {
                    Damage::Whole => last = whole.clone(),
                    Damage::Nothing => {}
                    Damage::Rect(c) => {
                        parts += 1;
                        let part = r.comp_region(cid, at(k), c);
                        for to in [Pack::Straight, Pack::Premultiplied, Pack::Alpha, Pack::Over([0.2, 0.5, 0.7])] {
                            assert!(r.comp_region_packed(cid, at(k), c, to) == part.packed(to), "{what} {depth:?} linear {linear}: bytes of frame {k}");
                        }
                        for (y, row) in part.data.chunks(part.width as usize).enumerate() {
                            let i = (c.y0 as usize + y) * last.width as usize + c.x0 as usize;
                            last.data[i..i + row.len()].copy_from_slice(row);
                        }
                    }
                }
                assert!(last == whole, "{what} {depth:?} linear {linear}: frame {k}");
            }
            assert!(parts > 0 || what == "turned", "{what} {depth:?} linear {linear}: every frame was drawn whole");
        }
    }
}

/// A frame drawn without a picture that may be there by now, or through a file that may have been
/// edited since, is not what the next one is patched from.
#[test]
fn frames_that_may_be_out_of_date_are_not_patched() {
    let dir = tempfile::tempdir().unwrap();
    let lut = dir.path().join("look.cube");
    std::fs::write(&lut, "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n").unwrap();
    let missing = std::sync::atomic::AtomicBool::new(false);
    let damage = |graded: bool| {
        let (p, cid) = scene(|p, comp, _| {
            let mut still = solid(p, comp, [1.0; 3], 40, 90);
            if graded {
                add_effect_200(p, &mut still, "ec.utility.applylut", &[("lut", Value::Str(lut.to_string_lossy().into_owned()))]);
            }
            comp.layers.push(still);
        });
        let r = Renderer { partial: Some(&missing), ..Renderer::new(&p, &NoFootage, RenderOpts::default()) };
        r.damage(cid, FrameRate::FPS_30.tick_of(1), FrameRate::FPS_30.tick_of(2), &DrawnRects::default())
    };
    assert!(matches!(damage(false), Damage::Rect(_)));
    assert_eq!(damage(true), Damage::Whole);
    missing.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(damage(false), Damage::Whole);
}

/// A matte of values without a number, which only 32 bpc keeps, reaches past the layer it cuts out;
/// and one of footage is read for a layer that is out of sight.
#[test]
fn mattes_that_reach_past_their_layer_are_not_patched() {
    use effectcraft_project::{BitDepth, Footage, FootageKind, ItemKind, MatteKind, TrackMatte};
    let strict = std::sync::OnceLock::new();
    let damage = |depth, level: f32, footage: bool| {
        let (mut p, cid) = scene(|p, comp, l| {
            let mut matte = solid(p, comp, [level, 0.5, 0.5], 200, 100);
            if footage {
                let f = Footage { path: "x".into(), kind: FootageKind::Still, width: 200, height: 100, has_video: true, ..Default::default() };
                let item = p.add_item("Still", effectcraft_color::Label::Aqua, None, ItemKind::Footage(f));
                matte.source = LayerSource::Footage { item };
                position(l, &[(FrameRate::FPS_30.tick_of(0), 900.0), (FrameRate::FPS_30.tick_of(5), 950.0)]);
            }
            matte.switches.video = false;
            l.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Luma });
            comp.layers.push(matte);
        });
        p.settings.bit_depth = depth;
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.vector_failure = footage.then_some(&strict);
        r.damage(cid, FrameRate::FPS_30.tick_of(1), FrameRate::FPS_30.tick_of(2), &DrawnRects::default())
    };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        assert!(matches!(damage(depth, 0.5, false), Damage::Rect(_)), "{depth:?}");
        assert_eq!(damage(depth, f32::NAN, false) == Damage::Whole, depth == BitDepth::Bpc32, "{depth:?}");
        assert_eq!(damage(depth, 0.5, true), Damage::Whole, "{depth:?}");
    }
}

#[test]
fn warm_precomp_damage_tracks_the_rotating_crop_at_both_shutters() {
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let end = Tick::from_seconds_f64(1.0);
    let mut inner = Comp::new(511, 257, FrameRate::FPS_30, end);
    let mut dot = solid(&mut p, &inner, [0.7, 0.3, 0.5], 17, 13);
    dot.props.prop_mut("transform/position").unwrap().value = Value::Vec3([278.0, 147.0, 0.0]);
    inner.layers.push(dot);
    let item = p.add_item("Inside", effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (511, 257), None);
    pre.switches.motion_blur = true;
    pre.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(80.0))];
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.push(pre);

    let cache = crate::LayerCache::new(32 << 20);
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    (r.cache, r.job) = (Some(&cache), Some(7));
    let (a, b) = (FrameRate::FPS_30.tick_of(8), FrameRate::FPS_30.tick_of(9));
    let rects = DrawnRects::default();
    assert_eq!(r.damage(cid, a, b, &rects), Damage::Whole);
    let mut patched = r.comp_frame_cpu(cid, a).packed(Pack::Straight);
    let Damage::Rect(rect) = r.damage(cid, a, b, &rects) else { panic!("expected a cached shutter crop") };
    let expected = Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame_cpu(cid, b).packed(Pack::Straight);
    assert_ne!(patched, expected);
    let patch = r.comp_region_packed(cid, b, rect, Pack::Straight);
    let row_bytes = 4 * (rect.x1 - rect.x0) as usize;
    for (y, row) in patch.chunks_exact(row_bytes).enumerate() {
        let from = 4 * ((rect.y0 as usize + y) * comp.width as usize + rect.x0 as usize);
        patched[from..from + row_bytes].copy_from_slice(row);
    }
    assert_eq!(patched, expected);
    r.job = Some(8);
    assert_eq!(r.damage(cid, a, b, &rects), Damage::Whole);
}

/// Precomps that hold still for a time, come twice, are blurred, tinted or echoed: frames of one
/// job, which keep the nested pictures they share, are the ones drawn without keeping any.
#[test]
fn nested_pictures_kept_for_a_job_match_ones_drawn_for_every_frame() {
    let (mut p, inner) = scene(|p, c, l| {
        // (blurred in its own comp, and only while it moves)
        c.enable_motion_blur = true;
        l.switches.motion_blur = true;
        let back = solid(p, c, [0.3, 0.1, 0.5], 200, 60);
        c.layers.push(back);
    });
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let nest = |p: &mut Project, outer: &mut Comp, edit: &dyn Fn(&mut Project, &mut Layer)| {
        let mut l = build::layer(p, outer, "Inner", LayerSource::Comp { item: inner }, (200, 100), None);
        l.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([45.0, 45.0, 100.0]);
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(80.0);
        edit(p, &mut l);
        outer.layers.push(l);
    };
    let ends = |a: Value, b: Value| vec![Keyframe::new(Tick::ZERO, a), Keyframe::new(FrameRate::FPS_30.tick_of(FRAMES), b)];
    nest(&mut p, &mut outer, &|_, l| l.props.prop_mut("transform/rotation").unwrap().keys = ends(Value::Scalar(0.0), Value::Scalar(90.0)));
    nest(&mut p, &mut outer, &|_, l| l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 30.0, 0.0]));
    nest(&mut p, &mut outer, &|p, l| {
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 30.0, 0.0]);
        add_effect_200(p, l, "ec.blur.gaussian", &[("blurriness", Value::Scalar(8.0))]);
    });
    nest(&mut p, &mut outer, &|p, l| {
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 70.0, 0.0]);
        add_effect_200(p, l, "ec.color.brightnesscontrast", &[]);
        l.props.prop_mut("effects/#1/brightness").unwrap().keys = ends(Value::Scalar(-40.0), Value::Scalar(60.0));
    });
    nest(&mut p, &mut outer, &|p, l| {
        l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([150.0, 70.0, 0.0]);
        l.start_time = FrameRate::FPS_30.tick_of(-3);
        add_effect_200(p, l, "ec.time.echo", &[]);
    });
    let cid = p.add_item("Outer", effectcraft_color::Label::Red, None, effectcraft_project::ItemKind::Comp(outer.into()));

    let plain = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let cache = crate::LayerCache::default();
    let mut job = Renderer::new(&p, &NoFootage, RenderOpts::default());
    (job.cache, job.job) = (Some(&cache), Some(1));
    let times: Vec<Tick> = (0..FRAMES).map(|k| FrameRate::FPS_30.tick_of(k)).collect();
    for batch in times.chunks(4) {
        for shared in job.shared_nested(cid, batch) {
            job.draw_nested(cid, shared);
        }
        assert!(job.shared_nested(cid, batch).is_empty(), "drawn once");
        for t in batch {
            assert!(job.comp_frame(cid, *t) == plain.comp_frame(cid, *t), "frame at {t:?}");
        }
    }
    // The hold in the middle is one picture for every layer that shows it as it is.
    let before = cache.stats();
    job.comp_frame(cid, times[12]);
    assert!(cache.stats().hits >= before.hits + 4 && cache.stats().entries <= before.entries + 1, "{before:?} {:?}", cache.stats());
}

/// A still whose file is away for a while, a LUT file that is edited, a plug-in's effect that reads
/// the time: a job that keeps nested pictures shows them as they are for each frame.
#[test]
fn nested_pictures_follow_what_the_project_does_not_tell() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
    use effectcraft_project::{Footage, FootageKind, ItemKind};

    struct Blink(PluginManifest);
    impl EffectPlugin for Blink {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, frame: &mut PluginFrame, _: &PluginParams, time: f64) -> Result<(), String> {
            let on = ((time * 30.0).round() as i64 % 2) as f32;
            frame.pixels.iter_mut().for_each(|p| *p = p.map(|v| v * on));
            Ok(())
        }
    }
    /// One still, not always there, and a movie nobody may read.
    struct Shelf {
        still: ItemId,
        there: AtomicBool,
    }
    impl crate::FootageSource for Shelf {
        fn frame(&self, item: ItemId, f: &Footage, _: Tick) -> Option<Arc<crate::Image>> {
            assert_eq!(item, self.still, "the wireframe's movie was read");
            self.there.load(Ordering::Relaxed).then(|| Arc::new(crate::Image::filled(f.width, f.height, [0.0, 0.0, 1.0, 1.0])))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let lut = dir.path().join("look.cube");
    let write = |level: u8, secs: u64| {
        std::fs::write(&lut, format!("LUT_1D_SIZE 2\n{level} {level} {level}\n{level} {level} {level}\n")).unwrap();
        let file = std::fs::File::options().write(true).open(&lut).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
    };
    write(0, 1_000);

    let (mut p, _, comp) = setup();
    let picture =
        |kind| Footage { path: "x".into(), kind, width: 60, height: 60, has_video: true, duration: Tick::from_seconds_f64(2.0), ..Default::default() };
    let still = p.add_item("Still", effectcraft_color::Label::Aqua, None, ItemKind::Footage(picture(FootageKind::Still)));
    let movie = p.add_item("Movie", effectcraft_color::Label::Aqua, None, ItemKind::Footage(picture(FootageKind::Video)));
    let mut outer = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut nest = |p: &mut Project, name: &str, l: Layer| {
        let mut inner = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        inner.layers.push(l);
        let item = p.add_item(name, effectcraft_color::Label::Red, None, ItemKind::Comp(inner.into()));
        let mut pre = build::layer(p, &outer, name, LayerSource::Comp { item }, (200, 100), None);
        // (it moves: only its comp's picture stays)
        let x = 100.0 - 60.0 * outer.layers.len() as f64;
        position(&mut pre, &[(Tick::ZERO, x), (FrameRate::FPS_30.tick_of(FRAMES), x + 90.0)]);
        outer.layers.push(pre);
        outer.layers.len() - 1
    };
    let l = build::layer(&mut p, &comp, "Still", LayerSource::Footage { item: still }, (60, 60), None);
    nest(&mut p, "Away", l);
    let mut l = solid(&mut p, &comp, [1.0; 3], 40, 90);
    add_effect_200(&mut p, &mut l, "ec.utility.applylut", &[("lut", Value::Str(lut.to_string_lossy().into_owned()))]);
    nest(&mut p, "Graded", l);
    let l = solid(&mut p, &comp, [0.9, 0.2, 0.2], 30, 60);
    let blink = nest(&mut p, "Blinking", l);
    let l = build::layer(&mut p, &comp, "Movie", LayerSource::Footage { item: movie }, (60, 60), None);
    let wire = nest(&mut p, "Wire", l);
    let spec = register_plugin(Arc::new(Blink(PluginManifest {
        id: "com.example.blink".into(),
        name: "Blink".into(),
        api: 1,
        category: "Stylize".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![],
    })))
    .unwrap();
    let mut next = p.next_id;
    let g = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut next), spec.name, [200.0, 100.0]);
    p.next_id = next;
    outer.layers[blink].props.sub_mut("effects").unwrap().children.push(g.into());
    outer.layers[blink].props.prop_mut("transform/position").unwrap().keys.clear();
    outer.layers[wire].switches.quality = effectcraft_project::Quality::Wireframe;
    let cid = p.add_item("Outer", effectcraft_color::Label::Red, None, ItemKind::Comp(outer.into()));

    let shelf = Shelf { still, there: AtomicBool::new(false) };
    let plain = Renderer::new(&p, &shelf, RenderOpts::default());
    let cache = crate::LayerCache::default();
    let mut job = Renderer::new(&p, &shelf, RenderOpts::default());
    (job.cache, job.job) = (Some(&cache), Some(1));
    let times: Vec<Tick> = (0..12).map(|k| FrameRate::FPS_30.tick_of(k)).collect();
    let mut frames = Vec::new();
    for (n, batch) in times.chunks(4).enumerate() {
        shelf.there.store(n > 0, Ordering::Relaxed);
        if n == 2 {
            write(1, 2_000);
        }
        for shared in job.shared_nested(cid, batch) {
            job.draw_nested(cid, shared);
        }
        for t in batch {
            let frame = job.comp_frame(cid, *t);
            assert!(frame == plain.comp_frame(cid, *t), "frame at {t:?}");
            frames.push(frame);
        }
    }
    let sum = |k: usize, c: usize| frames[k].data.iter().map(|p| p[c]).sum::<f32>();
    assert!(sum(4, 2) > sum(2, 2) && sum(8, 1) > sum(6, 1) && sum(1, 0) > sum(0, 0), "all three show");
}

#[derive(Default)]
struct CountValues(std::sync::atomic::AtomicUsize);

impl crate::ExprHost for CountValues {
    fn eval(&self, _: &crate::EvalCtx, _: &Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(value.clone())
    }
}

impl CountValues {
    fn take(&self) -> usize {
        self.0.swap(0, std::sync::atomic::Ordering::Relaxed)
    }
}

#[test]
fn checking_precomp_holds_does_not_materialize_instance_values() {
    use effectcraft_project::{Expression, GroupKind, ItemKind, essential};

    let (mut p, inner, mut outer) = setup();
    let mut layer = build::layer(&mut p, &outer, "Instance", LayerSource::Comp { item: inner }, (200, 100), None);
    let mut ids = build::Ids(&mut p.next_id);
    let mut live = ids.prop(&essential::match_id(1), "Live", Value::Scalar(50.0));
    live.expr = Some(Expression { text: "value".into(), enabled: true });
    let mut animated = ids.prop(&essential::match_id(2), "Animated", Value::Scalar(0.0));
    let t = outer.frame_duration();
    animated.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(t, Value::Scalar(80.0))];
    let malformed = ids.prop("eg-invalid", "Stale", Value::Scalar(1.0));
    let (bad, marked) = (malformed.uid, vec![live.uid, animated.uid]);
    let folder = ids.group("folder", "Folder").with(live).with(animated);
    let mut group = ids.group(essential::GROUP, "Controls").with(malformed).with(folder);
    group.kind = GroupKind::Essential { overridden: marked };
    layer.props.children.push(group.into());
    outer.layers.push(layer);
    let comp = p.add_item("Outer", effectcraft_color::Label::Red, None, ItemKind::Comp(outer.into()));
    let calls = CountValues::default();
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&calls);
    let ctx = r.eval_ctx(comp, t).unwrap();
    let layer = &ctx.comp.layers[0];
    assert!(r.precomp_source(&ctx, layer).is_none());
    assert_eq!(calls.take(), 0, "source eligibility needs no expression result");

    let values = crate::essential_overrides(&ctx, layer);
    let evaluated = calls.take();
    assert!(evaluated > 0);
    assert_eq!(values[1].value, Value::Scalar(80.0));
    assert!(!values[1].keys.is_empty());
    assert!(r.held_key(comp, t).is_some());
    assert_eq!(calls.take(), evaluated, "hash the live value without evaluating it again to detect overrides");

    // A marked but malformed property and a missing UID must not hide a
    // shareable source. The well-formed controls are now unmarked.
    let group = p.comp_mut(comp).unwrap().layers[0].props.sub_mut(essential::GROUP).unwrap();
    group.kind = GroupKind::Essential { overridden: vec![bad, u64::MAX] };
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.eval_ctx(comp, t).unwrap();
    let layer = &ctx.comp.layers[0];
    assert!(crate::essential_overrides(&ctx, layer).is_empty());
    assert!(r.precomp_source(&ctx, layer).is_some());
}

#[test]
fn precomp_planning_skips_unrelated_expressions_but_tracks_late_visibility() {
    use effectcraft_project::{Expression, ItemKind};

    let (mut p, inner, mut outer) = setup();
    let artwork = solid(&mut p, &outer, [0.3, 0.6, 0.1], 40, 40);
    p.comp_mut(inner).unwrap().layers.push(artwork);
    let mut live = solid(&mut p, &outer, [0.2, 0.1, 0.9], 20, 20);
    live.props.prop_mut("transform/opacity").unwrap().expr = Some(Expression { text: "value".into(), enabled: true });
    let mut late = build::layer(&mut p, &outer, "Late", LayerSource::Comp { item: inner }, (200, 100), None);
    let t = outer.frame_duration();
    late.in_point = t;
    late.props.prop_mut("transform/opacity").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.0)), Keyframe::new(t, Value::Scalar(0.0)), Keyframe::new(t + t, Value::Scalar(100.0))];
    let id = late.id;
    outer.layers.extend([live, late]);
    let comp = p.add_item("Outer", effectcraft_color::Label::Red, None, ItemKind::Comp(outer.into()));
    let (calls, cache) = (CountValues::default(), crate::LayerCache::default());
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&calls);
    (r.cache, r.job) = (Some(&cache), Some(1));
    let times = [Tick::ZERO, t, t + t, t + t + t];
    assert!(r.shared_nested(comp, &times[..3]).is_empty(), "only one visible sample");
    let shared = r.shared_nested(comp, &times);
    assert!(matches!(shared.as_slice(), [(at, layer)] if *layer == id && *at >= t + t));
    assert_eq!(calls.take(), 0, "a sibling's opacity is irrelevant to nested sharing");
    r.draw_nested(comp, shared[0]);
    let frame = r.comp_frame(comp, times[3]);
    assert!(calls.take() > 0, "rendering still evaluates the sibling");
    assert_eq!(frame, Renderer::new(&p, &NoFootage, r.opts).comp_frame(comp, times[3]));
}

/// A changing matte on a stationary screen-sized fill only changes pixels
/// under the two shutter footprints, including when the matte disappears.
#[test]
fn moving_matte_patches_match_full_frames_at_odd_edges_and_on_exit() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    for (kind, depth, blurred) in [
        (MatteKind::Alpha, BitDepth::Bpc8, true),
        (MatteKind::Luma, BitDepth::Bpc16, false),
        (MatteKind::AlphaInverted, BitDepth::Bpc16, true),
        (MatteKind::LumaInverted, BitDepth::Bpc8, false),
    ] {
        let (mut p, cid, mut comp) = setup();
        p.settings.bit_depth = depth;
        comp.width = 201;
        comp.height = 101;
        comp.enable_motion_blur = blurred;
        let mut matte = solid(&mut p, &comp, [0.1, 0.9, 0.3], 23, 17);
        matte.switches.video = false;
        matte.switches.motion_blur = blurred;
        matte.out_point = at(5);
        position(&mut matte, &[(at(0), 4.25), (at(4), 198.75)]);
        let mut fill = solid(&mut p, &comp, [0.8, 0.4, 0.5], comp.width, comp.height);
        fill.blend_mode = BlendMode::Screen;
        fill.track_matte = Some(TrackMatte { layer: matte.id, kind });
        let back = solid(&mut p, &comp, [0.2, 0.25, 0.4], comp.width, comp.height);
        comp.layers.extend([fill, matte, back]);
        *p.comp_mut(cid).unwrap() = comp;
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let rects = DrawnRects::default();
        let mut patched = r.comp_frame_cpu(cid, at(0));
        for k in 1..=5 {
            let full = r.comp_frame_cpu(cid, at(k));
            assert_ne!(patched, full);
            let Damage::Rect(c) = r.damage(cid, at(k - 1), at(k), &rects) else { panic!("no tile for {kind:?} at {k}") };
            assert!(c.y0 > 0 && c.y1 < full.height);
            assert_eq!((c.x0 | c.y0) & 1, 0);
            assert!(c.x1 == full.width || c.x1 & 1 == 0);
            let part = r.comp_region(cid, at(k), c);
            assert_eq!(r.comp_region_packed(cid, at(k), c, Pack::Straight), part.packed(Pack::Straight));
            for (j, row) in part.data.chunks_exact(part.width as usize).enumerate() {
                let i = (c.y0 as usize + j) * patched.width as usize + c.x0 as usize;
                patched.data[i..i + row.len()].copy_from_slice(row);
            }
            assert!(patched.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?} at {k}");
        }
        assert_eq!(r.damage(cid, at(5), at(6), &rects), Damage::Nothing);
    }
}

#[test]
fn moving_adjustment_matte_patches_include_changes_below_and_the_last_footprint() {
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        let (mut p, cid, mut comp) = setup();
        p.settings.bit_depth = BitDepth::Bpc8;
        comp.enable_motion_blur = true;
        let mut matte = solid(&mut p, &comp, [0.3, 0.8, 0.6], 13, 9);
        matte.switches.video = false;
        matte.switches.motion_blur = true;
        matte.out_point = at(2);
        position(&mut matte, &[(at(0), 109.25), (at(1), 134.75)]);
        let mut grade = solid(&mut p, &comp, [1.0; 3], 200, 100);
        grade.switches.adjustment = true;
        grade.switches.motion_blur = true;
        grade.track_matte = Some(TrackMatte { layer: matte.id, kind });
        add_effect_200(&mut p, &mut grade, "ec.channel.invert", &[]);
        let mut card = solid(&mut p, &comp, [0.6, 0.25, 0.2], 7, 11);
        position(&mut card, &[(at(0), 65.0), (at(1), 71.0)]);
        let back = solid(&mut p, &comp, [0.1, 0.3, 0.4], 200, 100);
        comp.layers.extend([grade, matte, card, back]);
        *p.comp_mut(cid).unwrap() = comp;
        let r = Renderer::new(&p, &NoFootage, Default::default());
        let rects = DrawnRects::default();
        let mut patched = r.comp_frame_cpu_packed(cid, at(0), Pack::Straight);
        for k in 1..=2 {
            let expected = r.comp_frame_cpu_packed(cid, at(k), Pack::Straight);
            assert_ne!(patched, expected);
            let Damage::Rect(c) = r.damage(cid, at(k - 1), at(k), &rects) else { panic!("missing {kind:?} patch at {k}") };
            assert!(c.x0 > 0 && c.y0 > 0 && c.x1 < 200 && c.y1 < 100);
            let tile = r.comp_region_packed(cid, at(k), c, Pack::Straight);
            let pitch = (c.x1 - c.x0) as usize * 4;
            for (j, row) in tile.chunks_exact(pitch).enumerate() {
                let i = ((c.y0 as usize + j) * 200 + c.x0 as usize) * 4;
                patched[i..i + pitch].copy_from_slice(row);
            }
            assert_eq!(patched, expected, "{kind:?} at {k}");
        }
        assert_eq!(r.damage(cid, at(2), at(3), &rects), Damage::Nothing);
    }
}

#[test]
fn a_moving_matte_cannot_bound_a_clock_driven_adjustment() {
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let (mut p, cid) = scene(|p, comp, layer| {
        let mut matte = layer.clone();
        matte.switches.video = false;
        *layer = solid(p, comp, [1.0; 3], 200, 100);
        layer.switches.adjustment = true;
        layer.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::AlphaInverted });
        add_effect_200(p, layer, "ec.stylize.strobe", &[]);
        let back = solid(p, comp, [0.1, 0.3, 0.4], 200, 100);
        comp.layers.extend([matte, back]);
    });
    p.settings.bit_depth = BitDepth::Bpc8;
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    assert_eq!(r.damage(cid, Tick::ZERO, FrameRate::FPS_30.tick_of(1), &DrawnRects::default()), Damage::Whole);
}

#[test]
fn an_inverted_matte_cannot_bound_a_changing_fill() {
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let (mut p, cid) = scene(|p, comp, layer| {
        let mut matte = layer.clone();
        matte.switches.video = false;
        *layer = solid(p, comp, [0.8, 0.4, 0.5], comp.width, comp.height);
        layer.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::AlphaInverted });
        layer.props.prop_mut("transform/opacity").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.0)), Keyframe::new(FrameRate::FPS_30.tick_of(2), Value::Scalar(50.0))];
        comp.layers.push(matte);
    });
    p.settings.bit_depth = BitDepth::Bpc8;
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let next = FrameRate::FPS_30.tick_of(1);
    assert_ne!(r.comp_frame_cpu(cid, Tick::ZERO).get(160, 50), r.comp_frame_cpu(cid, next).get(160, 50));
    assert_eq!(r.damage(cid, Tick::ZERO, next, &DrawnRects::default()), Damage::Whole);
}

#[test]
fn identical_matte_centres_do_not_hide_an_excursion_inside_the_shutter() {
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let frame = FrameRate::FPS_30.tick_of(1);
    let (mut p, cid) = scene(|p, comp, layer| {
        comp.enable_motion_blur = true;
        let mut matte = layer.clone();
        matte.switches.video = false;
        matte.switches.motion_blur = true;
        let hold = |t, x| Keyframe::new(Tick(t), Value::Vec3([x, 50.0, 0.0])).hold();
        matte.props.prop_mut("transform/position").unwrap().keys =
            vec![hold(0, 30.0), hold(frame.0 + frame.0 / 32, 160.0), hold(frame.0 + frame.0 / 5, 30.0)];
        *layer = solid(p, comp, [1.0; 3], comp.width, comp.height);
        layer.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
        comp.layers.push(matte);
    });
    p.settings.bit_depth = BitDepth::Bpc8;
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let before = r.comp_frame_cpu(cid, Tick::ZERO);
    let after = r.comp_frame_cpu(cid, frame);
    assert_ne!(before.get(160, 50), after.get(160, 50));
    let Damage::Rect(c) = r.damage(cid, Tick::ZERO, frame, &DrawnRects::default()) else { panic!("lost the shutter excursion") };
    assert!(c.x0 <= 30 && c.x1 > 160);
    let tile = r.comp_region(cid, frame, c);
    assert_eq!(tile, after.crop(i64::from(c.x0), i64::from(c.y0), c.x1 - c.x0, c.y1 - c.y0));
}

/// Equal center poses, different shutter motion, right-edge clipping, then
/// first the provider and then the consumer dropping out of the composition.
#[test]
fn a_hidden_shutter_matte_damages_both_landings_even_at_an_odd_edge() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    for (kind, mode, depth) in [
        (MatteKind::Alpha, BlendMode::Normal, BitDepth::Bpc8),
        (MatteKind::Luma, BlendMode::Screen, BitDepth::Bpc8),
        (MatteKind::Alpha, BlendMode::Screen, BitDepth::Bpc16),
    ] {
        let (mut p, id, mut comp) = setup();
        p.settings.bit_depth = depth;
        comp.width = 201;
        comp.height = 101;
        comp.enable_motion_blur = true;
        comp.shutter_phase = 0.0;
        let mut matte = solid(&mut p, &comp, [0.3, 0.6, 0.9], 17, 13);
        matte.switches.video = false;
        matte.switches.motion_blur = true;
        matte.out_point = at(3);
        position(&mut matte, &[(at(0), 197.25), (at(1), 197.25), (Tick(at(1).0 + at(1).0 / 4), 165.5), (at(2), 197.25)]);
        let mut fill = solid(&mut p, &comp, [0.9, 0.1, 0.4], 201, 101);
        fill.track_matte = Some(TrackMatte { layer: matte.id, kind });
        fill.blend_mode = mode;
        fill.out_point = at(4);
        fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(64.0);
        comp.layers.extend([matte, fill]);
        if mode == BlendMode::Screen {
            let back = solid(&mut p, &comp, [0.1, 0.2, 0.3], 201, 101);
            comp.layers.push(back);
        }
        *p.comp_mut(id).unwrap() = comp;
        let opts = RenderOpts { motion_blur: true, ..Default::default() };
        let r = Renderer::new(&p, &NoFootage, opts);
        let rects = DrawnRects::default();
        let mut last = r.comp_frame(id, at(0));
        for k in 1..=3 {
            let whole = r.comp_frame(id, at(k));
            assert!(last != whole);
            if k == 1 {
                // Some shutter samples never touch this strip. Their weights
                // must still count, even when the strip is rendered alone.
                let strip = crate::color::PxRect { x0: 164, y0: 48, x1: 170, y1: 52 };
                let cut = r.solid_matte_tile(id, at(k), strip).unwrap();
                assert_ne!(cut, last.crop(164, 48, 6, 4));
                assert_eq!(cut, whole.crop(164, 48, 6, 4));
            }
            let Damage::Rect(c) = r.damage(id, at(k - 1), at(k), &rects) else { panic!("missed matte damage at {k}") };
            assert!(c.x0 > 0 && c.x0 % 2 == 0 && c.x1 == whole.width && c.y0 > 0 && c.y1 < whole.height);
            let part = r.solid_matte_tile(id, at(k), c).expect("integer fill must take the tile path");
            assert_eq!(r.comp_region(id, at(k), c), part);
            for to in [Pack::Straight, Pack::Premultiplied, Pack::Alpha, Pack::Over([0.2, 0.5, 0.7])] {
                assert_eq!(r.comp_region_packed(id, at(k), c, to), part.packed(to));
            }
            for (y, row) in part.data.chunks(part.width as usize).enumerate() {
                let i = (c.y0 as usize + y) * last.width as usize + c.x0 as usize;
                last.data[i..i + row.len()].copy_from_slice(row);
            }
            assert!(last == whole, "{kind:?} {mode:?} {depth:?} frame {k}");
        }
        assert_eq!(r.damage(id, at(3), at(4), &rects), Damage::Nothing);
        assert_eq!(r.damage(id, at(2), at(2), &rects), Damage::Nothing);
        // A fractional fill edge must actually be sampled. Its old pixels
        // still have to be erased if the fill itself leaves first.
        let fill = &mut p.comp_mut(id).unwrap().layers[1];
        fill.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.25, 50.5, 0.0]);
        fill.out_point = at(2);
        let shifted = Renderer::new(&p, &NoFootage, opts);
        for k in 1..=2 {
            let Damage::Rect(c) = shifted.damage(id, at(k - 1), at(k), &rects) else { panic!("lost fill edge") };
            assert!(shifted.solid_matte_tile(id, at(k), c).is_none());
            let full = shifted.comp_frame(id, at(k));
            assert_eq!(shifted.comp_region(id, at(k), c), full.crop(i64::from(c.x0), i64::from(c.y0), c.x1 - c.x0, c.y1 - c.y0));
        }
        // A fixed fill can now use the inverted-matte proof. Move the
        // fill too so pixels outside both provider footprints change.
        let fill = &mut p.comp_mut(id).unwrap().layers[1];
        fill.track_matte.as_mut().unwrap().kind = MatteKind::AlphaInverted;
        position(fill, &[(at(0), 100.25), (at(1), 108.75)]);
        let inverted = Renderer::new(&p, &NoFootage, opts);
        assert_eq!(inverted.damage(id, at(0), at(1), &DrawnRects::default()), Damage::Whole);
    }
}

/// A moving card can stay local even if the provider is a full-size
/// solid or an inverted shutter that vanishes before the card does.
#[test]
fn moving_card_tiles_rebuild_the_exterior_of_an_inverted_matte() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    for (kind, moving) in [
        (MatteKind::Luma, false),
        (MatteKind::AlphaInverted, true),
        (MatteKind::LumaInverted, true),
    ] {
        let (mut p, id, mut comp) = setup();
        p.settings.bit_depth = BitDepth::Bpc8;
        comp.width = 201;
        comp.height = 101;
        comp.enable_motion_blur = true;
        let (w, h) = if moving { (13, 9) } else { (comp.width, comp.height) };
        let mut mask = solid(&mut p, &comp, [0.8, 0.47, 0.2], w, h);
        mask.switches.video = false;
        mask.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(71.0);
        if moving {
            mask.switches.motion_blur = true;
            mask.out_point = at(2);
            position(&mut mask, &[(at(0), 35.25), (at(2), 5.75)]);
        }
        let mut card = solid(&mut p, &comp, [0.86, 0.13, 0.45], 33, 19);
        card.switches.motion_blur = true;
        card.track_matte = Some(TrackMatte { layer: mask.id, kind });
        card.blend_mode = BlendMode::Screen;
        position(&mut card, &[(at(0), 4.25), (at(3), 97.5)]);
        let base = solid(&mut p, &comp, [0.2, 0.1, 0.25], comp.width, comp.height);
        comp.layers.extend([card, mask, base]);
        *p.comp_mut(id).unwrap() = comp;
        for scale in [1.0, 0.5] {
            let r = Renderer::new(&p, &NoFootage, RenderOpts { scale, ..Default::default() });
            // Profiling forces the reference to materialize the provider.
            let timings = std::sync::Mutex::default();
            let reference = Renderer { profile: Some(&timings), ..r };
            let mut last = reference.comp_frame_cpu(id, at(0));
            let rects = DrawnRects::default();
            for k in 1..=3 {
                let next = reference.comp_frame_cpu(id, at(k));
                assert_ne!(last, next);
                let Damage::Rect(c) = r.damage(id, at(k - 1), at(k), &rects) else { panic!("lost card for {kind:?} at {k}") };
                let patch = r.solid_matte_tile(id, at(k), c).expect("card must avoid the whole canvas");
                let crop = next.crop(i64::from(c.x0), i64::from(c.y0), c.x1 - c.x0, c.y1 - c.y0);
                assert_eq!(r.comp_region_packed(id, at(k), c, Pack::Straight), crop.packed(Pack::Straight));
                for (j, row) in patch.data.chunks_exact(patch.width as usize).enumerate() {
                    let i = (c.y0 as usize + j) * last.width as usize + c.x0 as usize;
                    last.data[i..i + row.len()].copy_from_slice(row);
                }
                assert!(last.data.iter().zip(&next.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?}, {scale}, {k}");
            }
        }
    }
}

#[test]
fn a_sliding_solid_wipe_dirties_one_strip_until_its_opacity_changes() {
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};

    let at = |k| FrameRate::FPS_30.tick_of(k);
    for (kind, dx, dy) in [
        (MatteKind::Alpha, 1.0, 0.0),
        (MatteKind::Luma, -1.0, 0.0),
        (MatteKind::AlphaInverted, 0.0, 1.0),
        (MatteKind::LumaInverted, 0.0, -1.0),
    ] {
        let (mut p, id, mut comp) = setup();
        p.settings.bit_depth = BitDepth::Bpc8;
        let mut matte = solid(&mut p, &comp, [0.1, 0.8, 0.65], 200, 100);
        matte.switches.video = false;
        matte.props.prop_mut("transform/position").unwrap().keys = [5.0, 7.0, 9.0]
            .into_iter()
            .enumerate()
            .map(|(k, d)| Keyframe::new(at(k as i64), Value::Vec3([100.0 + dx * d, 50.0 + dy * d, 0.0])))
            .collect();
        matte.props.prop_mut("transform/opacity").unwrap().keys = vec![Keyframe::new(at(1), Value::Scalar(66.0)), Keyframe::new(at(2), Value::Scalar(31.0))];
        let mut fill = solid(&mut p, &comp, [0.4, 0.8, 0.32], 200, 100);
        fill.track_matte = Some(TrackMatte { layer: matte.id, kind });
        comp.layers.extend([matte, fill]);
        *p.comp_mut(id).unwrap() = comp;
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let rects = DrawnRects::default();
        let Damage::Rect(c) = r.damage(id, at(0), at(1), &rects) else { panic!("lost the moving edge of {kind:?}") };
        let mut last = r.comp_frame_cpu(id, at(0));
        let next = r.comp_frame_cpu(id, at(1));
        assert_ne!(last, next);
        assert!(if dx != 0.0 { c.x1 - c.x0 < last.width / 8 } else { c.y1 - c.y0 < last.height / 8 });
        let strip = r.comp_region(id, at(1), c);
        for (j, row) in strip.data.chunks_exact(strip.width as usize).enumerate() {
            let i = (j + c.y0 as usize) * last.width as usize + c.x0 as usize;
            last.data[i..i + row.len()].copy_from_slice(row);
        }
        assert_eq!(last, next, "{kind:?}");
        assert_ne!(next.get(100, 50), r.comp_frame_cpu(id, at(2)).get(100, 50));
        assert_eq!(r.damage(id, at(1), at(2), &rects), Damage::Whole);
    }
}
