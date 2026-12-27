//! Which edits may keep a frame's key? One keyframe is moved at another time, for every property of
//! every built-in effect and of each layer kind, and a frame whose key stays must show the picture
//! a fresh render of the edited project does. This is what tells an effect or layer that looks at
//! other times without being listed as one that does.
//!
//! `EFFECTCRAFT_KEY_CORPUS=full` widens the parameters the effects are tried with.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use effectcraft_keyframe::ShapePath;
use effectcraft_project::props::ParamUi;
use effectcraft_project::{Footage, FootageKind, MaskMode, Node, PropGroup, Property, styles};
use rayon::prelude::*;

use super::*;
use crate::FootageSource;

const W: u32 = 48;
const H: u32 = 36;
/// The moved keyframe is at one end of the comp, the next one here.
const MIDDLE: i64 = 6;
const LAST: i64 = 12;

/// Footage whose every frame differs.
struct Ramp;

impl FootageSource for Ramp {
    fn frame(&self, _: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        let k = f.frame_rate.frame_at(t) as f32;
        let mut image = Image::new(f.width, f.height);
        for y in 0..f.height {
            for x in 0..f.width {
                image.set(x, y, [(x as f32 + k) / 40.0 % 1.0, y as f32 / f.height as f32, k / 16.0 % 1.0, 1.0]);
            }
        }
        Some(Arc::new(image))
    }
}

fn comp() -> Comp {
    Comp::new(W, H, FrameRate::FPS_30, at(LAST + 1))
}

/// The `i`th other value of a property. `None`: it isn't changed here.
fn other(p: &Property, i: usize) -> Option<Value> {
    let f = [0.25, 0.6, 0.4, 0.85][i % 4];
    let nudge = [3.0, -7.0, 11.0, 17.0][i % 4];
    Some(match (&p.value, &p.ui) {
        (Value::Scalar(_), ParamUi::Mask) => return None,
        (Value::Scalar(_), ParamUi::Slider { slider_min, slider_max, decimals, .. }) => {
            let v = slider_min + (slider_max - slider_min) * f;
            Value::Scalar(if *decimals == 0 { v.round() } else { v })
        }
        (Value::Scalar(_), ParamUi::Percent) => Value::Scalar(100.0 * f),
        (Value::Scalar(v), _) => Value::Scalar(v + nudge),
        (Value::Vec2(v), _) => Value::Vec2([v[0] + nudge, v[1] - nudge / 2.0]),
        (Value::Vec3(v), _) => Value::Vec3([v[0] + nudge, v[1] - nudge / 2.0, v[2]]),
        (Value::Color(_), _) => Value::Color([f, 1.0 - f, f * f, 1.0]),
        (Value::Bool(b), _) => Value::Bool(*b == (i % 2 == 0)),
        (Value::Enum(v), ParamUi::Popup { options }) if options.len() > 1 => Value::Enum((v + 1 + i as u32) % options.len() as u32),
        (Value::Path(_), _) => Value::Path(ShapePath::rect([W as f64 / 2.0 + nudge, H as f64 / 2.0], 16.0 + nudge, 14.0)),
        (Value::Text(d), _) => Value::Text(Box::new(effectcraft_keyframe::TextDoc { text: ["Ka", "Wi", "Te", "Mo"][i % 4].into(), ..(**d).clone() })),
        _ => return None,
    })
}

/// A project to edit. `on`: the comps whose layers' properties are moved, by the layer's index.
struct Scene {
    p: Project,
    top: ItemId,
    on: Vec<(ItemId, usize)>,
}

#[derive(Default)]
struct Tally {
    cases: usize,
    /// Edits that show at the end they are made at.
    shown: usize,
    kept: usize,
    renewed: usize,
    /// Pictures of renewed keys that had not changed, of those looked at.
    spared: usize,
    wrong: Vec<String>,
    failed: BTreeSet<String>,
}

impl Tally {
    fn add(&mut self, o: Tally) {
        self.cases += o.cases;
        self.shown += o.shown;
        self.kept += o.kept;
        self.renewed += o.renewed;
        self.spared += o.spared;
        self.wrong.extend(o.wrong);
        self.failed.extend(o.failed);
    }
}

fn same(a: &Image, b: &Image) -> bool {
    (a.width, a.height) == (b.width, b.height) && a.data.iter().flatten().map(|v| v.to_bits()).eq(b.data.iter().flatten().map(|v| v.to_bits()))
}

/// Move the first and the last keyframe of property `uid`.
fn move_keys(s: &Scene, (comp, index): (ItemId, usize), uid: u64) -> Option<Tally> {
    let mut p = s.p.clone();
    let l = layer(&mut p, comp, index);
    let path = l.props.path_of(uid)?;
    let name = format!("{}/{path}", l.name);
    let prop = l.props.find_mut(uid)?;
    if prop.static_only || matches!(prop.ui, ParamUi::Hidden) {
        return None;
    }
    if prop.keys.is_empty() {
        prop.keys = (0..3).map(|i| Some(Keyframe::new(at(MIDDLE * i as i64), other(prop, i)?))).collect::<Option<_>>()?;
    }
    let moved = other(prop, 3)?;
    let ends = [(0, 0, [MIDDLE, 9, LAST]), (prop.keys.len() - 1, LAST, [1, 4, MIDDLE])];
    let mut tally = Tally::default();
    for (key, end, elsewhere) in ends {
        let mut edited = p.clone();
        layer(&mut edited, comp, index).props.find_mut(uid)?.keys[key].value = moved.clone();
        let (a, b) = (Renderer::new(&p, &Ramp, RenderOpts::default()), Renderer::new(&edited, &Ramp, RenderOpts::default()));
        let (ka, kb) = (FrameKeys::new(&a, s.top), FrameKeys::new(&b, s.top));
        let unchanged = |k| same(&a.comp_frame(s.top, at(k)), &b.comp_frame(s.top, at(k)));
        let keeps = |k| {
            let key = a.frame_key(s.top, at(k), &ka);
            key.is_some() && key == b.frame_key(s.top, at(k), &kb)
        };
        tally.cases += 1;
        let shows = !unchanged(end);
        tally.shown += usize::from(shows);
        if shows && keeps(end) {
            tally.wrong.push(format!("{name} frame {end}, the moved one"));
        }
        for (n, k) in elsewhere.into_iter().enumerate() {
            if keeps(k) {
                tally.kept += 1;
                if !unchanged(k) {
                    tally.wrong.push(format!("{name} key {key} frame {k}"));
                }
            } else {
                tally.renewed += 1;
                // (one of the three tells enough)
                tally.spared += usize::from(n == 1 && unchanged(k));
            }
        }
    }
    Some(tally)
}

fn sweep(s: &Scene) -> Tally {
    let mut all = Vec::new();
    for &(comp, i) in &s.on {
        s.p.comp(comp).unwrap().layers[i].props.visit_props(&mut |p| all.push(((comp, i), p.uid)));
    }
    let tallies: Vec<_> = all
        .into_par_iter()
        .map(|(on, uid)| {
            catch_unwind(AssertUnwindSafe(|| move_keys(s, on, uid))).unwrap_or_else(|_| {
                let failed = s.p.comp(on.0).unwrap().layers[on.1].props.path_of(uid).into_iter().collect();
                Some(Tally { failed, ..Default::default() })
            })
        })
        .collect();
    let mut sum = Tally::default();
    tallies.into_iter().flatten().for_each(|t| sum.add(t));
    sum
}

/// What every effect is tried on: a moving tile in a comp, graded and moved, over a moving layer
/// that the effect's layer parameters read, footage, a camera and a light.
fn effect_scene(id: &str, how: usize) -> Scene {
    let mut p = Project::default();
    let mut leaf = comp();
    let mut tile = solid(&mut p, &leaf, [0.9, 0.3, 0.1], 20, 16);
    tile.name = "Tile".into();
    leaf.layers.push(tile);
    let leaf = p.add_item("Leaf", Label::Red, None, ItemKind::Comp(leaf.into()));
    let mut top = comp();
    let mut subject = build::layer(&mut p, &top, "Subject", LayerSource::Comp { item: leaf }, (W, H), None);
    let mut read = solid(&mut p, &top, [0.2, 0.8, 0.5], 30, 20);
    read.name = "Read".into();
    let size = [W as f64, H as f64];
    super::super::add_effect(&mut p, &mut subject, "ec.color.brightnesscontrast", size, &[]);
    super::super::add_effect(&mut p, &mut subject, id, size, &[]);
    let Some(Node::Group(fx)) = subject.props.sub_mut("effects").unwrap().children.last_mut() else { panic!() };
    fx.walk_mut(&mut |p| {
        if matches!(p.value, Value::Layer(_)) {
            p.value = Value::Layer(Some(read.id.0));
        } else if how > 0
            && let Some(v) = other(p, how - 1)
        {
            p.value = v;
        }
    });
    let mut camera = build::layer(&mut p, &top, "Camera", LayerSource::Camera, (W, H), None);
    camera.props.prop_mut("transform/rotationY").unwrap().value = Value::Scalar(4.0);
    let light = build::layer(&mut p, &top, "Light", LayerSource::Light { kind: Default::default() }, (W, H), None);
    let footage = clip(&mut p, &top);
    top.layers.extend([camera, light, subject, read, footage]);
    let top = p.add_item("Top", Label::Red, None, ItemKind::Comp(top.into()));
    Scene { p, top, on: vec![(top, 2)] }
}

fn clip(p: &mut Project, comp: &Comp) -> Layer {
    let f = Footage {
        path: "ramp.mov".into(),
        kind: FootageKind::Video,
        width: W,
        height: H,
        frame_rate: FrameRate::FPS_30,
        duration: at(LAST + 1),
        has_video: true,
        ..Default::default()
    };
    let item = p.add_item("Ramp", Label::SeaFoam, None, ItemKind::Footage(f));
    build::layer(p, comp, "Clip", LayerSource::Footage { item }, (W, H), None)
}

fn uid(l: &Layer, path: &str) -> u64 {
    l.props.prop(path).unwrap().uid
}

/// The effect's own parameters, then what feeds it: the grade before it, its layer's place, what
/// is in the layer, the layer it reads, and the camera and light.
fn try_effect(id: &str, how: usize, params: bool) -> Tally {
    let s = effect_scene(id, how);
    let top = s.p.comp(s.top).unwrap();
    let LayerSource::Comp { item: leaf } = top.layers[2].source else { panic!() };
    let mut on: Vec<((ItemId, usize), u64)> = vec![
        ((s.top, 2), uid(&top.layers[2], "effects/#1/brightness")),
        ((s.top, 2), uid(&top.layers[2], "transform/position")),
        ((leaf, 0), uid(&s.p.comp(leaf).unwrap().layers[0], "transform/position")),
        ((s.top, 3), uid(&top.layers[3], "transform/position")),
        ((s.top, 0), uid(&top.layers[0], "transform/position")),
        ((s.top, 1), uid(&top.layers[1], "transform/position")),
    ];
    if params {
        let Some(Node::Group(fx)) = top.layers[2].props.sub("effects").unwrap().children.last() else { panic!() };
        fx.visit_props(&mut |p| on.push(((s.top, 2), p.uid)));
    }
    let mut sum = Tally::default();
    for (on, uid) in on {
        match catch_unwind(AssertUnwindSafe(|| move_keys(&s, on, uid))) {
            Ok(t) => sum.add(t.unwrap_or_default()),
            Err(_) => drop(sum.failed.insert(format!("uid {uid}, tried {how}"))),
        }
    }
    sum
}

fn report(what: &str, all: &BTreeMap<String, Tally>) -> Vec<String> {
    let mut sum = Tally::default();
    let mut wrong = Vec::new();
    for (name, t) in all {
        if !t.wrong.is_empty() {
            eprintln!("WRONG {name}: {} of {} kept, first {}", t.wrong.len(), t.kept, t.wrong[0]);
            wrong.push(name.clone());
        }
        if !t.failed.is_empty() {
            eprintln!("FAILED {name}: {:?}", t.failed);
        }
        sum.cases += t.cases;
        sum.shown += t.shown;
        sum.kept += t.kept;
        sum.renewed += t.renewed;
        sum.spared += t.spared;
    }
    let keeping = all.values().filter(|t| t.kept > 0).count();
    eprintln!(
        "{what}: {} classes, {keeping} keep keys, {} edits, {} show, {} frames kept and compared, {} renewed, {} of a third of those needlessly, {} classes wrong",
        all.len(),
        sum.cases,
        sum.shown,
        sum.kept,
        sum.renewed,
        sum.spared,
        wrong.len()
    );
    assert!(all.values().all(|t| t.failed.is_empty()), "a render failed");
    assert!(2 * sum.shown >= sum.cases && sum.kept > 0, "{what}: too few edits show to tell");
    wrong
}

#[test]
fn a_kept_key_shows_a_fresh_picture_whatever_effect_is_fed_or_set() {
    let full = std::env::var("EFFECTCRAFT_KEY_CORPUS").is_ok_and(|v| v == "full");
    let tried: Vec<_> = effectcraft_effects::registry().iter().flat_map(|s| (0..if full { 3 } else { 2 }).map(move |how| (s.id, how))).collect();
    let tallies: Vec<_> = tried.into_par_iter().map(|(id, how)| (id.to_string(), try_effect(id, how, full || how == 1))).collect();
    let mut all: BTreeMap<String, Tally> = BTreeMap::new();
    tallies.into_iter().for_each(|(id, t)| all.entry(id).or_default().add(t));
    let wrong = report("effects", &all);
    assert!(wrong.is_empty(), "stale pictures under a kept key: {wrong:?}");
}

/// Layers of each kind, with all that a layer of its kind can hold.
fn kinds() -> Vec<(&'static str, Scene)> {
    let scene = |make: &dyn Fn(&mut Project, &mut Comp)| {
        let mut p = Project::default();
        let mut c = comp();
        make(&mut p, &mut c);
        let made = c.layers.len();
        let mut back = solid(&mut p, &c, [0.2, 0.3, 0.5], W, H);
        back.name = "Back".into();
        c.layers.push(back);
        let top = p.add_item("Top", Label::Red, None, ItemKind::Comp(c.into()));
        Scene { p, top, on: (0..made).map(|i| (top, i)).collect() }
    };
    fn push(g: &mut PropGroup, path: &str, child: PropGroup) {
        g.sub_mut(path).unwrap().children.push(child.into());
    }
    let title = |p: &mut Project, c: &Comp| {
        let mut l = build::layer(p, c, "Title", LayerSource::Text, (W, H), None);
        let Value::Text(d) = &mut l.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        (d.text, d.size) = ("Kig".into(), 16.0);
        l
    };
    let animated = move |kind: &'static str, selector: &'static str| {
        move |p: &mut Project, c: &mut Comp| {
            let mut l = title(p, c);
            let ids = &mut build::Ids(&mut p.next_id);
            let props = build::text_anim_props(ids, kind, false);
            let mut a = build::text_animator(ids, "Animator", props);
            a.sub_mut("selectors").unwrap().children.push(build::text_selector(ids, selector, "Selector").unwrap().into());
            l.props.sub_mut("text").unwrap().sub_mut("animators").unwrap().children.push(a.into());
            c.layers.push(l);
        }
    };
    let shape = |ops: &'static [&'static str]| {
        move |p: &mut Project, c: &mut Comp| {
            let mut l = build::layer(p, c, "Shape", LayerSource::Shape, (W, H), None);
            let ids = &mut build::Ids(&mut p.next_id);
            let mut items = vec![
                build::shape_rect(ids, [22.0, 16.0], [0.0; 2], 2.0),
                build::shape_star(ids, true, 5.0, [6.0, 2.0], 12.0, 6.0),
                build::shape_trim(ids, 0.0, 90.0, 0.0),
                build::shape_repeater(ids, 2.0, [8.0, 0.0]),
            ];
            items.extend(ops.iter().map(|op| build::shape_simple_op(ids, op).unwrap()));
            items.extend([build::shape_stroke(ids, [1.0; 4], 2.0), build::shape_fill(ids, [0.9, 0.5, 0.1, 1.0])]);
            push(&mut l.props, "contents", build::shape_group(ids, "Group", items));
            c.layers.push(l);
        }
    };
    let deep = |advanced: bool| {
        move |p: &mut Project, c: &mut Comp| {
            if advanced {
                c.renderer = effectcraft_project::Renderer::Advanced3D;
            }
            let camera = build::layer(p, c, "Camera", LayerSource::Camera, (W, H), None);
            let light = build::layer(p, c, "Light", LayerSource::Light { kind: Default::default() }, (W, H), None);
            let mut card = solid(p, c, [0.9, 0.5, 0.2], 26, 20);
            card.name = "Card".into();
            card.switches.three_d = true;
            c.layers.extend([camera, light, card]);
            if advanced {
                c.layers.push(build::layer(p, c, "Cube", LayerSource::Primitive { kind: Default::default() }, (W, H), None));
            }
        }
    };
    let nested = |blurred: bool, remapped: bool| {
        move |p: &mut Project, c: &mut Comp| {
            let mut leaf = comp();
            leaf.enable_motion_blur = blurred;
            let mut tile = solid(p, &leaf, [0.9, 0.3, 0.1], 20, 16);
            tile.switches.motion_blur = blurred;
            position(&mut tile, &[(at(0), 8.0), (at(LAST), 40.0)]);
            leaf.layers.push(tile);
            let leaf = p.add_item("Leaf", Label::Red, None, ItemKind::Comp(leaf.into()));
            let mut l = build::layer(p, c, "Inner", LayerSource::Comp { item: leaf }, (W, H), None);
            if remapped {
                let ids = &mut build::Ids(&mut p.next_id);
                let mut remap = ids.prop("timeRemap", "Time Remap", Value::Scalar(0.0));
                remap.keys = [(0, 0.3), (MIDDLE, 0.1), (LAST, 0.2)].map(|(k, v)| Keyframe::new(at(k), Value::Scalar(v))).into();
                l.props.children.insert(0, Node::Prop(remap));
            }
            c.layers.push(l);
        }
    };
    vec![
        (
            "masks",
            scene(&|p, c| {
                let mut l = solid(p, c, [0.9, 0.5, 0.2], W, H);
                let ids = &mut build::Ids(&mut p.next_id);
                for (i, mode) in [MaskMode::Add, MaskMode::Subtract].into_iter().enumerate() {
                    let path = ShapePath::ellipse([20.0 + 6.0 * i as f64, 18.0], 24.0, 20.0);
                    push(&mut l.props, "masks", build::mask(ids, "Mask", path, mode, [0; 3]));
                }
                c.layers.push(l);
            }),
        ),
        (
            "layer styles",
            scene(&|p, c| {
                let mut l = solid(p, c, [0.9, 0.5, 0.2], 24, 18);
                let ids = &mut build::Ids(&mut p.next_id);
                for (id, _) in styles::STYLES {
                    styles::add_style(&mut l, ids, id, &c.global_light, true).unwrap();
                }
                c.layers.push(l);
            }),
        ),
        (
            "matte, parent and adjustment",
            scene(&|p, c| {
                let mut grade = solid(p, c, [1.0; 3], W, 20);
                grade.name = "Grade".into();
                grade.switches.adjustment = true;
                super::super::add_effect(p, &mut grade, "ec.color.brightnesscontrast", [W as f64, 20.0], &[]);
                let null = build::layer(p, c, "Null", LayerSource::Null, (10, 10), None);
                let mut matte = solid(p, c, [0.6; 3], 20, 20);
                matte.name = "Matte".into();
                matte.switches.video = false;
                let mut shown = solid(p, c, [0.9, 0.5, 0.2], 40, 30);
                shown.name = "Shown".into();
                shown.parent = Some(null.id);
                shown.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Luma });
                c.layers.extend([grade, null, matte, shown]);
            }),
        ),
        (
            "motion blur",
            scene(&|p, c| {
                c.enable_motion_blur = true;
                let null = build::layer(p, c, "Null", LayerSource::Null, (10, 10), None);
                let mut l = solid(p, c, [0.9, 0.5, 0.2], 20, 20);
                l.switches.motion_blur = true;
                l.parent = Some(null.id);
                c.layers.extend([null, l]);
            }),
        ),
        ("a nested comp", scene(&nested(false, false))),
        ("a remapped comp", scene(&nested(false, true))),
        ("a blurred remapped comp", scene(&nested(true, true))),
        (
            "footage",
            scene(&|p, c| {
                let l = clip(p, c);
                c.layers.push(l);
            }),
        ),
        ("3D", scene(&deep(false))),
        ("advanced 3D", scene(&deep(true))),
        ("shapes", scene(&shape(&["round", "offset", "pucker", "twist", "zigzag", "merge"]))),
        ("wiggling shapes", scene(&shape(&["wiggle", "wiggler"]))),
        ("title", scene(&animated("position", "range"))),
        ("title, whole transform", scene(&animated("transformAll", "range"))),
        ("title, tracking", scene(&animated("tracking", "range"))),
        ("title, characters", scene(&animated("characterOffset", "range"))),
        ("title, blur", scene(&animated("blur", "range"))),
        ("title, colour", scene(&animated("fillColor", "range"))),
        ("title, wiggly", scene(&animated("position", "wiggly"))),
    ]
}

#[test]
fn a_kept_key_shows_a_fresh_picture_whatever_a_layer_holds() {
    let all: BTreeMap<String, Tally> = kinds().into_iter().map(|(name, s)| (name.to_string(), sweep(&s))).collect();
    let wrong = report("layers", &all);
    assert!(wrong.is_empty(), "stale pictures under a kept key: {wrong:?}");
}
