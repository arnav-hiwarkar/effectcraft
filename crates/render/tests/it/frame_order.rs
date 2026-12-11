//! Export renders a job's frames in parallel and out of order, one per rayon worker, all sharing
//! the job's layer cache (`effectcraft-export`'s pipeline). That is only correct while a frame's
//! pixels depend on its time alone: hidden per-frame state in a layer, effect or cache key would
//! give silently wrong frames. This renders one animated CPU motion-graphics comp sequentially
//! without a cache (the reference), and sequentially, shuffled and in parallel with a shared
//! cache, and requires the same pixels for every frame index.

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, Project, PropGroup, Solid};
use effectcraft_render::{Image, LayerCache, RenderOpts, Renderer};
use effectcraft_time::{FrameRate, Tick};
use rayon::prelude::*;

const W: u32 = 96;
const H: u32 = 64;
const FRAMES: usize = 24;
const RATE: FrameRate = FrameRate::FPS_24;

fn time(k: usize) -> Tick {
    RATE.tick_of(k as i64)
}

fn keys(l: &mut Layer, path: &str, from: Value, to: Value) {
    l.props.prop_mut(path).unwrap().keys = vec![Keyframe::new(Tick::ZERO, from), Keyframe::new(time(FRAMES - 1), to)];
}

fn shape(p: &mut Project, comp: &Comp, name: &str, items: impl FnOnce(&mut Ids) -> Vec<PropGroup>) -> Layer {
    let mut l = build::layer(p, comp, name, LayerSource::Shape, (W, H), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let items = items(&mut ids);
    let group = build::shape_group(&mut ids, name, items);
    p.next_id = next;
    l.props.sub_mut("contents").unwrap().children.push(group.into());
    l
}

fn blur(p: &mut Project, l: &mut Layer, blurriness: f64) {
    let spec = effectcraft_effects::find("ec.blur.gaussian").unwrap();
    let mut next = p.next_id;
    let mut effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [W as f64, H as f64]);
    p.next_id = next;
    effect.prop_mut("blurriness").unwrap().value = Value::Scalar(blurriness);
    l.props.sub_mut("effects").unwrap().children.push(effect.into());
}

/// A 96×64 comp, one second at 24 fps:
/// - a static blurred ellipse in the bottom-left corner (`STATIC_X`, `STATIC_Y`), cached once per job;
/// - a motion-blurred square that slides right and turns (transform-only animation);
/// - a square whose size and colour animate (its content changes every frame);
/// - a precomp of a solid fading in, its layer moving down.
fn scene() -> (Project, ItemId) {
    let mut p = Project::default();
    let mut outer = Comp::new(W, H, RATE, time(FRAMES));
    outer.enable_motion_blur = true;
    let mut inner = Comp::new(32, 32, RATE, time(FRAMES));

    let mut still =
        shape(&mut p, &outer, "Static", |ids| vec![build::shape_ellipse(ids, [16.0, 12.0], [14.0, 55.0]), build::shape_fill(ids, [0.2, 0.7, 0.3, 1.0])]);
    still.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
    still.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0; 3]);
    blur(&mut p, &mut still, 3.0);

    let mut slide =
        shape(&mut p, &outer, "Slide", |ids| vec![build::shape_rect(ids, [14.0, 14.0], [0.0, 0.0], 2.0), build::shape_fill(ids, [0.9, 0.4, 0.1, 1.0])]);
    slide.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
    keys(&mut slide, "transform/position", Value::Vec3([12.0, 22.0, 0.0]), Value::Vec3([84.0, 22.0, 0.0]));
    keys(&mut slide, "transform/rotation", Value::Scalar(0.0), Value::Scalar(180.0));
    slide.switches.motion_blur = true;

    let mut grow = shape(&mut p, &outer, "Grow", |ids| vec![build::shape_rect(ids, [4.0, 4.0], [0.0, 0.0], 0.0), build::shape_fill(ids, [0.1, 0.3, 0.9, 1.0])]);
    grow.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
    grow.props.prop_mut("transform/position").unwrap().value = Value::Vec3([48.0, 8.0, 0.0]);
    keys(&mut grow, "contents/#1/contents/#1/size", Value::Vec2([4.0, 4.0]), Value::Vec2([12.0, 10.0]));
    keys(&mut grow, "contents/#1/contents/#2/color", Value::Color([0.1, 0.3, 0.9, 1.0]), Value::Color([0.9, 0.9, 0.2, 1.0]));

    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [0.8, 0.2, 0.6], width: 20, height: 20, pixel_aspect: 1.0 }));
    let mut fade = build::layer(&mut p, &inner, "Fade", LayerSource::Solid { item: sid }, (20, 20), None);
    keys(&mut fade, "transform/opacity", Value::Scalar(10.0), Value::Scalar(100.0));
    inner.layers = vec![fade].into();
    let pre = p.add_item("Pre", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let mut nested = build::layer(&mut p, &outer, "Pre", LayerSource::Comp { item: pre }, (32, 32), None);
    keys(&mut nested, "transform/position", Value::Vec3([76.0, 36.0, 0.0]), Value::Vec3([76.0, 46.0, 0.0]));

    outer.layers = vec![slide, grow, nested, still].into();
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    (p, cid)
}

/// The bottom-left corner only the static layer draws into.
const STATIC_X: std::ops::Range<i64> = 0..28;
const STATIC_Y: std::ops::Range<i64> = 46..64;

fn render(p: &Project, cid: ItemId, k: usize, cache: Option<&LayerCache>) -> Image {
    let opts = RenderOpts { motion_blur: true, ..Default::default() };
    let mut r = Renderer::new(p, &effectcraft_render::NoFootage, opts);
    r.cache = cache;
    r.comp_frame(cid, time(k))
}

/// Render every frame in `order`, sharing one layer cache, and return them by frame index.
fn in_order(p: &Project, cid: ItemId, order: &[usize]) -> (Vec<Image>, LayerCache) {
    let cache = LayerCache::default();
    let mut frames: Vec<Option<Image>> = vec![None; FRAMES];
    for &k in order {
        frames[k] = Some(render(p, cid, k, Some(&cache)));
    }
    (frames.into_iter().map(Option::unwrap).collect(), cache)
}

fn max_diff(a: &Image, b: &Image) -> f32 {
    a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..4).map(move |c| (p[c] - q[c]).abs())).fold(0.0, f32::max)
}

fn assert_same(name: &str, reference: &[Image], frames: &[Image]) {
    for (k, (want, got)) in reference.iter().zip(frames).enumerate() {
        assert!(want == got, "{name}: frame {k} differs from the sequential uncached render (max channel diff {})", max_diff(want, got));
    }
}

#[test]
fn frames_are_the_same_in_any_render_order() {
    let (p, cid) = scene();
    let reference: Vec<Image> = (0..FRAMES).map(|k| render(&p, cid, k, None)).collect();

    // The fixture is not vacuous: neighbouring frames differ, the static corner does not.
    for (k, pair) in reference.windows(2).enumerate() {
        assert!(pair[0] != pair[1], "frames {k} and {} are identical: nothing animates", k + 1);
        for y in STATIC_Y {
            for x in STATIC_X {
                assert_eq!(pair[1].get(x, y), reference[0].get(x, y), "the static corner changed at frame {} ({x}, {y})", k + 1);
            }
        }
    }
    assert!(STATIC_Y.flat_map(|y| STATIC_X.map(move |x| (x, y))).any(|(x, y)| reference[0].get(x, y)[3] > 0.5), "the static layer draws nothing in its corner");

    let sequential: Vec<usize> = (0..FRAMES).collect();
    let (frames, cache) = in_order(&p, cid, &sequential);
    assert_same("sequential", &reference, &frames);
    assert!(cache.stats().hits > 0, "the shared layer cache was never used");

    // 7 is coprime with 24: every frame once, neighbours far apart, the last frame early.
    let shuffled: Vec<usize> = (0..FRAMES).map(|i| (i * 7 + 5) % FRAMES).rev().collect();
    let (frames, _) = in_order(&p, cid, &shuffled);
    assert_same("shuffled", &reference, &frames);

    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let cache = LayerCache::default();
    let frames: Vec<Image> = pool.install(|| (0..FRAMES).into_par_iter().with_max_len(1).map(|k| render(&p, cid, k, Some(&cache))).collect());
    assert_same("parallel", &reference, &frames);
    assert!(cache.stats().hits > 0, "the parallel render's shared layer cache was never used");
}
