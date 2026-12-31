//! A precomp that fills the frame hides the layers below it, once its pixels turned out opaque.

use effectcraft_project::{BitDepth, Expression, Footage, FootageKind, Layer};

use super::*;
use crate::pipeline::MASKED_SOURCE_BUILDS;
use crate::{Image, NoFootage, RenderOpts, Renderer};

/// A solid that multiplies, over a precomp, over a blurred solid. The solid that fills the precomp
/// moves a pixel to the right in the second frame: its first column is clear there.
fn scene(depth: BitDepth) -> (Project, ItemId, Tick) {
    let (mut p, id, comp) = setup();
    p.settings.bit_depth = depth;
    let gap = comp.frame_duration();
    let mut fill = solid(&mut p, &comp, [0.2, 0.7, 0.4], 200, 100);
    let at = |x| Value::Vec3([x, 50.0, 0.0]);
    fill.props.prop_mut("transform/position").unwrap().keys = vec![Keyframe::new(Tick::ZERO, at(100.0)), Keyframe::new(gap, at(101.0))];
    let mut inner = comp.clone();
    inner.layers.push(fill);
    let item = p.add_item("Inner", Label::Red, None, ItemKind::Comp(inner.into()));
    let pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item }, (200, 100), None);
    let mut above = solid(&mut p, &comp, [0.8, 0.6, 0.3], 60, 40);
    above.blend_mode = BlendMode::Multiply;
    let mut below = solid(&mut p, &comp, [0.9, 0.3, 0.1], 200, 100);
    add_effect_200(&mut p, &mut below, "ec.blur.gaussian", &[("blurriness", Value::Scalar(9.0))]);
    p.comp_mut(id).unwrap().layers.extend([above, pre, below]);
    (p, id, gap)
}

/// The frame, and how many layers' pictures were made for it.
fn draw(p: &Project, id: ItemId, t: Tick, precomp_cover: bool) -> (Image, usize) {
    let mut r = Renderer::new(p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    r.job = Some(1);
    r.precomp_cover = precomp_cover;
    MASKED_SOURCE_BUILDS.set(0);
    let image = r.comp_frame_cpu(id, t);
    (image, MASKED_SOURCE_BUILDS.get())
}

/// How many pictures drawing the precomp first saves. The frame has to stay the same to the bit.
fn saved(p: &Project, id: ItemId, t: Tick) -> isize {
    let (expected, all) = draw(p, id, t, false);
    let (actual, made) = draw(p, id, t, true);
    let bits = |img: &Image| img.data.iter().map(|px| px.map(f32::to_bits)).collect::<Vec<_>>();
    assert!(bits(&actual) == bits(&expected), "a different frame at {t:?}");
    all as isize - made as isize
}

#[test]
fn a_precomp_hides_what_is_below_it_only_in_frames_without_a_clear_pixel() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
        let (p, id, gap) = scene(depth);
        assert!(saved(&p, id, Tick::ZERO) > 0, "{depth:?}");
        // The layer below shows in one column, and the precomp is not drawn a second time for it.
        assert_eq!(saved(&p, id, gap), 0, "{depth:?}");
        let shown = draw(&p, id, gap, true).0;
        assert!(shown.get(0, 50)[0] > shown.get(0, 50)[1] && shown.get(1, 50)[0] < shown.get(1, 50)[1]);
        assert!(saved(&p, id, Tick::ZERO) > 0, "{depth:?}, after a frame with a gap");
    }
}

#[test]
fn a_precomp_that_is_not_placed_plainly_hides_nothing() {
    let check = |what: &str, change: &dyn Fn(&mut Layer)| {
        let (mut p, id, _) = scene(BitDepth::Bpc8);
        change(&mut p.comp_mut(id).unwrap().layers[1]);
        assert_eq!(saved(&p, id, Tick::ZERO), 0, "{what}");
    };
    let set = |path: &'static str, v: Value| move |l: &mut Layer| l.props.prop_mut(path).unwrap().value = v.clone();
    check("faded", &set("transform/opacity", Value::Scalar(99.0)));
    check("between pixels", &set("transform/position", Value::Vec3([100.5, 50.0, 0.0])));
    check("a pixel off", &set("transform/position", Value::Vec3([101.0, 50.0, 0.0])));
    check("resampled", &set("transform/scale", Value::Vec3([110.0, 110.0, 100.0])));
    check("screened", &|l| l.blend_mode = BlendMode::Screen);
    check("cut to what is below", &|l| l.preserve_transparency = true);
    check("collapsed", &|l| l.switches.collapse = true);
    check("expression", &|l| l.props.prop_mut("transform/opacity").unwrap().expr = Some(Expression { text: "value".into(), enabled: true }));
    let (p, id, _) = scene(BitDepth::Bpc32);
    assert_eq!(saved(&p, id, Tick::ZERO), 0, "unrounded");
}

#[test]
fn a_precomp_with_an_expression_inside_is_drawn_in_its_turn() {
    let (mut p, id, _) = scene(BitDepth::Bpc8);
    let LayerSource::Comp { item } = p.comp(id).unwrap().layers[1].source else { panic!("a precomp") };
    p.comp_mut(item).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().expr = Some(Expression { text: "value".into(), enabled: true });
    assert_eq!(saved(&p, id, Tick::ZERO), 0);
}

/// A strict export still fails on a movie it can't read: right below the precomp, in a comp below it, or
/// in the precomp itself.
#[test]
fn a_precomp_hides_no_missing_movie_from_a_strict_export() {
    for place in ["below", "nested below", "inside"] {
        let (mut p, id, _) = scene(BitDepth::Bpc8);
        let comp = p.comp(id).unwrap().clone();
        let movie = Footage {
            path: "missing.mp4".into(),
            kind: FootageKind::Video,
            has_video: true,
            width: 200,
            height: 100,
            duration: comp.duration,
            frame_rate: comp.frame_rate,
            ..Default::default()
        };
        let item = p.add_item("Missing", Label::Aqua, None, ItemKind::Footage(movie));
        let mut lost = build::layer(&mut p, &comp, "Missing", LayerSource::Footage { item }, (200, 100), None);
        if place == "nested below" {
            let mut inner = Comp::new(200, 100, FrameRate::FPS_30, comp.duration);
            inner.layers.push(lost);
            let item = p.add_item("Lower", Label::Red, None, ItemKind::Comp(inner.into()));
            lost = build::layer(&mut p, &comp, "Lower", LayerSource::Comp { item }, (200, 100), None);
        }
        if place == "inside" {
            let LayerSource::Comp { item } = comp.layers[1].source else { panic!("a precomp") };
            p.comp_mut(item).unwrap().layers = [lost].into_iter().collect();
        } else {
            p.comp_mut(id).unwrap().layers.push(lost);
        }
        let strict = |precomp_cover| {
            let failure = Default::default();
            let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            r.job = Some(1);
            r.vector_failure = Some(&failure);
            r.precomp_cover = precomp_cover;
            let image = r.comp_frame_cpu(id, Tick::ZERO);
            (image, failure.get().cloned())
        };
        let (image, why) = strict(true);
        assert!(why.as_ref().is_some_and(|why| why.contains("missing.mp4")), "{place}");
        assert_eq!((image, why), strict(false), "{place}");
    }
}

#[test]
fn one_pixel_one_alpha_step_short_of_opaque_keeps_the_backdrop() {
    let (mut p, id, gap) = scene(BitDepth::Bpc16);
    let LayerSource::Comp { item } = p.comp(id).unwrap().layers[1].source else { panic!("a precomp") };
    let inner = p.comp(item).unwrap().clone();
    // Fill the gap except for its last pixel, then back that pixel with almost opaque black.
    let mut strip = solid(&mut p, &inner, [0.0; 3], 1, 99);
    strip.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.5, 49.5, 0.0]);
    let mut backing = solid(&mut p, &inner, [0.0; 3], 200, 100);
    let alpha = 1.0 - 1.0 / BitDepth::Bpc16.levels().unwrap();
    backing.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(f64::from(alpha) * 100.0);
    p.comp_mut(item).unwrap().layers.extend([strip, backing]);
    let frame = draw(&p, item, gap, false).0;
    assert_eq!(frame.get(0, 99)[3], alpha);
    assert_eq!(frame.data.iter().filter(|px| px[3] != 1.0).count(), 1);
    assert_eq!(saved(&p, id, gap), 0);
}
