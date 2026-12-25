//! [`Renderer::held_key`]: frames with one key show one picture, and a hold has one key.

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{AutoOrient, Comp, ItemId, Layer, LayerSource, Project, build};
use effectcraft_time::{FrameRate, Tick};

use super::{add_effect_200, setup, solid};
use crate::{NoFootage, RenderOpts, Renderer};

const FRAMES: i64 = 30;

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

fn position(l: &mut Layer, keys: &[(Tick, f64)]) {
    l.props.prop_mut("transform/position").unwrap().keys = keys.iter().map(|(t, x)| Keyframe::new(*t, Value::Vec3([*x, 50.0, 0.0]))).collect();
}

/// A square that moves over frames 0 to 5 and 20 to 25, holding between.
fn slide(p: &mut Project, comp: &Comp) -> Layer {
    let mut l = solid(p, comp, [0.2, 0.6, 0.9], 40, 40);
    let at = |k| FrameRate::FPS_30.tick_of(k);
    position(&mut l, &[(at(0), 30.0), (at(5), 100.0), (at(20), 100.0), (at(25), 170.0)]);
    l
}

fn scene(edit: impl FnOnce(&mut Project, &mut Comp, &mut Layer)) -> (Project, ItemId) {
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
    use crate::cache::{Damage, DrawnRects};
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
        // (a matte that is blurred is not followed)
        comp.layers.iter_mut().for_each(|l| l.track_matte = None);
    };
    let shadow = |p: &mut Project, comp: &mut Comp, l: &mut Layer| {
        busy(p, comp, l);
        add_effect_200(p, l, "ec.perspective.dropshadow", &[("softness", Value::Scalar(9.0))]);
    };
    type Edit<'e> = &'e dyn Fn(&mut Project, &mut Comp, &mut Layer);
    for (what, edit) in [("plain", &busy as Edit), ("blurred", &blur), ("shadow", &shadow)] {
        for (depth, linear) in [(BitDepth::Bpc8, false), (BitDepth::Bpc32, false), (BitDepth::Bpc32, true)] {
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
                        for (y, row) in part.data.chunks(part.width as usize).enumerate() {
                            let i = (c.y0 as usize + y) * last.width as usize + c.x0 as usize;
                            last.data[i..i + row.len()].copy_from_slice(row);
                        }
                    }
                }
                assert!(last == whole, "{what} {depth:?} linear {linear}: frame {k}");
            }
            assert!(parts > 0, "{what} {depth:?} linear {linear}: every frame was drawn whole");
        }
    }
}
