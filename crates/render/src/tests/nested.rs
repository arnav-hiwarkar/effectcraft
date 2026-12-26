//! Nested compositions: Preserve frame rate when nested or in render queue, Preserve resolution
//! when nested.

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build;
use effectcraft_project::render_queue::RenderSettings;
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::render_frame;

fn s(x: f64) -> Tick {
    Tick::from_seconds_f64(x)
}

/// A 30 fps outer comp nesting a 10 fps 100×100 comp whose 10×10 solid moves from x=10 (0 s)
/// to x=90 (2 s). Returns (project, outer, inner).
fn nested(preserve_rate: bool, preserve_res: bool) -> (Project, ItemId, ItemId) {
    let mut p = Project::default();
    let outer = Comp::new(100, 100, FrameRate::FPS_30, s(4.0));
    let mut inner = Comp::new(100, 100, FrameRate::from_f64(10.0), s(4.0));
    inner.preserve_frame_rate = preserve_rate;
    inner.preserve_resolution = preserve_res;
    let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 10, height: 10, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &inner, "S", LayerSource::Solid { item: sid }, (10, 10), None);
    l.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([10.0, 50.0, 0.0])), Keyframe::new(s(2.0), Value::Vec3([90.0, 50.0, 0.0]))];
    inner.layers.push(l);
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.clone().into()));
    let pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (100, 100), None);
    p.comp_mut(cid).unwrap().layers.push(pre);
    (p, cid, iid)
}

#[test]
fn a_comp_preserving_its_frame_rate_shows_only_its_own_frames_when_nested() {
    // 2/30 s falls between the nested comp's frames 0 (0 s) and 1 (0.1 s).
    let between = s(2.0 / 30.0);
    let (p, cid, _) = nested(false, false);
    assert_ne!(render_frame(&p, cid, between, 1.0).data, render_frame(&p, cid, Tick::ZERO, 1.0).data, "follows the outer comp's frames");
    let (p, cid, _) = nested(true, false);
    assert_eq!(render_frame(&p, cid, between, 1.0).data, render_frame(&p, cid, Tick::ZERO, 1.0).data, "holds its own frame 0");
    assert_ne!(render_frame(&p, cid, s(0.1), 1.0).data, render_frame(&p, cid, Tick::ZERO, 1.0).data, "then its frame 1");
}

#[test]
fn the_render_queue_keeps_a_preserved_frame_rate() {
    let (p, _, iid) = nested(true, false);
    let settings = RenderSettings { frame_rate: Some(FrameRate::FPS_30), ..Default::default() };
    assert_eq!(settings.rate(p.comp(iid).unwrap()), FrameRate::from_f64(10.0));
    let (p, _, iid) = nested(false, false);
    assert_eq!(settings.rate(p.comp(iid).unwrap()), FrameRate::FPS_30);
}

#[test]
fn a_comp_preserving_its_resolution_renders_full_size_and_lands_in_place() {
    for preserve in [false, true] {
        let (p, cid, _) = nested(false, preserve);
        let img = render_frame(&p, cid, Tick::ZERO, 0.5);
        assert_eq!((img.width, img.height), (50, 50));
        // The solid covers x 5..15, y 45..55 in the 100×100 comp: 2.5..7.5, 22.5..27.5 at half size.
        assert!(img.get(5, 25)[3] > 0.99, "preserve {preserve}: inside");
        assert!(img.get(20, 25)[3] < 0.01 && img.get(5, 40)[3] < 0.01, "preserve {preserve}: outside");
    }
}

#[test]
fn a_nested_comp_shows_nothing_past_its_end() {
    for collapse in [false, true] {
        let mut p = Project::default();
        let outer = Comp::new(100, 100, FrameRate::FPS_30, s(4.0));
        // A 1 s comp with a solid covering it for 4 s (longer than the comp itself).
        let mut inner = Comp::new(100, 100, FrameRate::FPS_30, s(1.0));
        let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 1.0, 1.0], width: 100, height: 100, pixel_aspect: 1.0 }));
        let mut l = build::layer(&mut p, &inner, "S", LayerSource::Solid { item: sid }, (100, 100), None);
        l.out_point = s(4.0);
        inner.layers.push(l);
        let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.clone().into()));
        // The precomp layer is trimmed out to 3 s, past the nested comp's end.
        let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (100, 100), None);
        pre.out_point = s(3.0);
        pre.switches.collapse = collapse;
        p.comp_mut(cid).unwrap().layers.push(pre);
        assert!(render_frame(&p, cid, s(0.5), 1.0).get(50, 50)[3] > 0.99, "collapse {collapse}: inside its span");
        assert!(render_frame(&p, cid, s(2.0), 1.0).get(50, 50)[3] < 0.01, "collapse {collapse}: past its end");
    }
}

/// Three one-frame cards, with the first and last clipped at opposite
/// edges. The remap revisits a pair after a backwards jump and an empty frame.
fn remapped_cards() -> (Project, ItemId, ItemId) {
    let mut p = Project::default();
    let rate = FrameRate::FPS_30;
    let mut outer = Comp::new(513, 257, rate, s(1.0));
    outer.enable_frame_blending = true;
    let mut inner = outer.clone();
    for (i, x) in [1.0, 203.0, 510.5].into_iter().enumerate() {
        let mut card = super::solid(&mut p, &inner, [0.2, 0.5, 0.9], 12, 8);
        card.in_point = rate.tick_of(i as i64);
        card.out_point = rate.tick_of(i as i64 + 1);
        card.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 151.0, 0.0]);
        inner.layers.push(card);
    }
    let iid = p.add_item("Cards", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut pre = build::layer(&mut p, &outer, "Remap", LayerSource::Comp { item: iid }, (513, 257), None);
    pre.switches.frame_blend = effectcraft_project::FrameBlend::FrameMix;
    let mut tr = build::Ids(&mut p.next_id).prop("timeRemap", "Time Remap", Value::Scalar(0.0));
    tr.keys = [1.5, 0.5, 3.0, 1.5, 2.0]
        .into_iter()
        .enumerate()
        .map(|(i, frame)| Keyframe::new(rate.tick_of(i as i64), Value::Scalar(frame / 30.0)))
        .collect();
    pre.props.children.push(effectcraft_project::Node::Prop(tr));
    super::add_effect(&mut p, &mut pre, "ec.time.echo", [513.0, 257.0], &[("numberOfEchoes", Value::Scalar(2.0)), ("echoTime", Value::Scalar(-1.0 / 30.0))]);
    outer.layers.push(pre);
    let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    (p, cid, iid)
}

#[test]
fn nested_window_tracks_both_remapped_neighbors_before_trim() {
    use crate::{NoFootage, RenderOpts, Renderer};
    use effectcraft_project::BitDepth;

    let (mut p, cid, iid) = remapped_cards();
    for (preserve, depth) in [(false, BitDepth::Bpc8), (true, BitDepth::Bpc16), (false, BitDepth::Bpc32)] {
        p.settings.bit_depth = depth;
        p.comp_mut(iid).unwrap().preserve_frame_rate = preserve;
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let outer = p.comp(cid).unwrap();
        let layer = &outer.layers[0];
        for i in [0, 1, 2, 3, 4, 0] {
            let ctx = r.ctx(cid, outer, outer.frame_rate.tick_of(i));
            let mut expected = r.nested_source(&ctx, layer, iid).unwrap();
            if i == 0 {
                assert!(expected.img.get(203, 151)[3] > 0.0);
                assert_eq!(expected.img.get(510, 151)[3] > 0.0, !preserve);
            }
            let full = expected.img.data.len();
            expected.trim();
            let compact = Renderer { compact: r.compact_for(&ctx, layer), ..r };
            // Directly inspect the nested draw, before nested_buf could trim
            // an accidentally allocated full canvas and hide the regression.
            let actual = compact.nested_source(&ctx, layer, iid).unwrap();
            assert!(actual.img.data.len() < full);
            assert_eq!(actual.offset, expected.offset);
            assert_eq!((actual.img.width, actual.img.height), (expected.img.width, expected.img.height));
            assert_eq!(actual.img.data, expected.img.data, "frame {i}, preserve rate {preserve}");
        }
    }
}

/// The second endpoint already flushed its opaque base before the last
/// small card. The remaining deferred writes alone cannot describe it.
#[test]
fn nested_mix_keeps_a_materialized_second_frame() {
    use crate::{NoFootage, RenderOpts, Renderer};

    let (mut p, cid, iid) = remapped_cards();
    let inner = p.comp(iid).unwrap().clone();
    let mut base = super::solid(&mut p, &inner, [0.8, 0.3, 0.1], inner.width, inner.height);
    base.in_point = inner.frame_rate.tick_of(2);
    p.comp_mut(iid).unwrap().layers.push(base);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let layer = &ctx.comp.layers[0];
    let expected = r.nested_source(&ctx, layer, iid).unwrap();
    assert!(expected.img.get(0, 0)[3] > 0.0);
    let compact = Renderer { compact: r.compact_for(&ctx, layer), ..r };
    let actual = compact.nested_source(&ctx, layer, iid).unwrap();
    assert_eq!(actual.offset, expected.offset);
    assert_eq!(actual.img.data, expected.img.data);
}

/// A comp-sized solid trips the deferred memory limit but only a sliver
/// lands on the last rows. Its bytes and the two cards all contribute.
#[test]
fn frame_mix_trims_a_flushed_byte_backdrop_before_expansion() {
    use crate::{NoFootage, RenderOpts, Renderer};

    let (mut p, cid, iid) = remapped_cards();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
    let inner = p.comp(iid).unwrap().clone();
    let mut base = super::solid(&mut p, &inner, [0.8, 0.3, 0.1], inner.width, inner.height);
    base.in_point = inner.frame_rate.tick_of(2);
    base.props.prop_mut("transform/position").unwrap().value = Value::Vec3([744.5, 368.5, 0.0]);
    p.comp_mut(iid).unwrap().layers.push(base);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let layer = &ctx.comp.layers[0];
    let mut expected = r.nested_source(&ctx, layer, iid).unwrap();
    let full = expected.img.data.len();
    for (x, y) in [(203, 151), (510, 151), (512, 256)] {
        assert!(expected.img.get(x, y)[3] > 0.0);
    }
    expected.trim();
    let compact = Renderer { compact: r.compact_for(&ctx, layer), ..r };
    let actual = compact.nested_source(&ctx, layer, iid).unwrap();
    assert!(actual.img.data.len() < full);
    assert_eq!(actual.offset, expected.offset);
    assert_eq!(actual.img.data, expected.img.data);
}

#[test]
fn echo_windows_survive_backward_scrubs_and_a_subpixel_second_neighbor() {
    use crate::{LayerCache, NoFootage, RenderOpts, Renderer};

    let (mut p, cid, iid) = remapped_cards();
    let opts = RenderOpts::default();
    for fractional in [false, true] {
        if fractional {
            p.comp_mut(iid).unwrap().layers[2].props.prop_mut("transform/position").unwrap().value = Value::Vec3([510.5, 151.0 + 1.0 / 3.0, 0.0]);
        }
        // Profiled layers draw immediately onto a full canvas before trim.
        let profile = std::sync::Mutex::new(Vec::new());
        let mut reference = Renderer::new(&p, &NoFootage, opts);
        reference.profile = Some(&profile);
        let cache = LayerCache::default();
        let mut r = Renderer::new(&p, &NoFootage, opts);
        r.job = Some(1);
        r.cache = Some(&cache);
        for i in [3, 2, 4, 3] {
            let t = FrameRate::FPS_30.tick_of(i);
            let expected = reference.comp_frame(cid, t);
            let actual = r.comp_frame(cid, t);
            assert!(expected.data.iter().any(|p| p[3] > 0.0));
            assert_eq!(actual.data, expected.data, "frame {i}, fractional {fractional}");
        }
    }
}
