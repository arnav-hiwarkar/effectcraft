//! Original synthetic content shutters. Compare to retaining all rendered
//! samples, including their per-time offsets and the eager fallback policy.

use super::*;
use crate::{NoFootage, RenderOpts};
use effectcraft_keyframe::{Keyframe, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_time::FrameRate;

fn eager(r: &Renderer, ctx: &EvalCtx, layer: &Layer, times: &[Tick]) -> Buf {
    let samples: Vec<_> = times.iter().map(|t| r.source(&ctx.at(*t), layer).unwrap()).collect();
    let scale = samples[0].scale;
    let offset = [0, 1].map(|i| samples.iter().map(|b| b.offset[i]).fold(f64::MIN, f64::max));
    let w = samples.iter().map(|b| offset[0] - b.offset[0] + b.img.width as f64).fold(0.0, f64::max).ceil();
    let h = samples.iter().map(|b| offset[1] - b.offset[1] + b.img.height as f64).fold(0.0, f64::max).ceil();
    let mut img = Image::new(w as u32, h as u32);
    for b in &samples {
        let m = Mat3::translate(vec2(offset[0] - b.offset[0], offset[1] - b.offset[1]));
        effectcraft_raster::accumulate_warp(&mut img, &b.img, &m, Sampling::Bilinear, 1.0 / samples.len() as f32);
    }
    Buf { img, offset, scale }
}

fn identical(got: Buf, want: Buf) {
    assert_eq!((got.scale, got.offset), (want.scale, want.offset));
    assert_eq!((got.img.width, got.img.height), (want.img.width, want.img.height));
    for (i, (a, b)) in got.img.data.iter().zip(&want.img.data).enumerate() {
        assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "pixel {i}");
    }
}

fn scene() -> (Project, effectcraft_project::ItemId, Comp) {
    let mut project = Project::default();
    let comp = Comp::new(321, 177, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let id = project.add_item("Shutter", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (project, id, comp)
}

fn rect(p: &mut Project, comp: &Comp, end: [f64; 2]) -> Layer {
    let mut layer = build::layer(p, comp, "Moving path", LayerSource::Shape, (comp.width, comp.height), None);
    let mut ids = Ids(&mut p.next_id);
    let mut path = build::shape_rect(&mut ids, [139.0, 87.0], [0.0, 0.0], 3.5);
    let keys = |a, b| vec![Keyframe::new(Tick::ZERO, Value::Vec2(a)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec2(b))];
    path.prop_mut("position").unwrap().keys = keys([-0.25, 3.75], end);
    path.prop_mut("size").unwrap().keys = keys([139.0, 87.0], [9.0, 5.0]);
    let fill = build::shape_fill(&mut ids, [0.81, 0.27, 0.32, 0.67]);
    let group = build::shape_group(&mut ids, "Path", vec![path, fill]);
    layer.props.sub_mut("contents").unwrap().children.push(group.into());
    layer
}

#[test]
fn fractional_shutter_mixes_plans_with_small_sources_in_the_original_order() {
    let (mut project, id, comp) = scene();
    let layer = rect(&mut project, &comp, [-42.625, 28.5]);
    let r = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&project, id, &comp, Tick::ZERO);
    let times = [0.0, 0.125, 0.25, 0.625, 1.0].map(Tick::from_seconds_f64);
    assert!(matches!(r.content_sample(&ctx, &layer, true).unwrap().source, Source::Deferred(_)));
    assert!(matches!(r.content_sample(&ctx.at(times[4]), &layer, true).unwrap().source, Source::Ready(_)));
    identical(r.blurred_source(&ctx, &layer, &times).unwrap(), eager(&r, &ctx, &layer, &times));
}

#[test]
fn glyph_shutter_keeps_empty_samples_in_the_denominator() {
    let (mut project, id, comp) = scene();
    let mut layer = build::layer(&mut project, &comp, "Title", LayerSource::Text, (comp.width, comp.height), None);
    let times = [0.0, 0.5, 1.0].map(Tick::from_seconds_f64);
    let doc = |s: &str| Value::Text(Box::new(TextDoc { text: s.into(), size: 110.0, ..Default::default() }));
    layer.props.prop_mut("text/sourceText").unwrap().keys =
        vec![Keyframe::new(times[0], doc("Ink")), Keyframe::new(times[1], doc("")), Keyframe::new(times[2], doc("Type"))];
    let r = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&project, id, &comp, Tick::ZERO);
    assert!(matches!(r.content_sample(&ctx.at(times[2]), &layer, true).unwrap().source, Source::Deferred(_)));
    let blank = r.source(&ctx.at(times[1]), &layer).unwrap();
    assert!(blank.img.data.iter().all(|p| p[3] == 0.0));
    let expected = eager(&r, &ctx, &layer, &times);
    assert!(expected.img.data.iter().any(|p| p[3] > 0.0));
    identical(r.blurred_source(&ctx, &layer, &times).unwrap(), expected);
}

#[test]
fn distant_origins_decline_the_union_before_allocating_it() {
    let a = SourceWindow { size: [139, 87], offset: [-0.25, 3.75], scale: 1.0 };
    let b = SourceWindow { offset: [12000.0, -12000.0], ..a };
    assert!(SourceWindow::union([a, b].into_iter()).is_none());
}

#[test]
fn incompatible_scales_render_only_the_center_result() {
    let (mut project, id, comp) = scene();
    let mut scaled = rect(&mut project, &comp, [12.0, 8.0]);
    let times = [Tick::ZERO, Tick::from_seconds_f64(1.0)];
    scaled.props.prop_mut("transform/scale").unwrap().keys =
        vec![Keyframe::new(times[0], Value::Vec3([100.0; 3])), Keyframe::new(times[1], Value::Vec3([200.0; 3]))];
    let r = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&project, id, &comp, Tick::from_seconds_f64(0.5));
    assert_ne!(r.raster_scale(&ctx.at(times[0]), &scaled), r.raster_scale(&ctx.at(times[1]), &scaled));
    identical(r.blurred_source(&ctx, &scaled, &times).unwrap(), r.source(&ctx, &scaled).unwrap());
}

#[test]
fn styled_shutter_defers_resolved_ink_and_repaints_after_an_edit() {
    let (mut project, id, mut comp) = scene();
    comp.enable_motion_blur = true;
    comp.motion_blur_samples = 4;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = -180.0;
    let mut layer = build::layer(&mut project, &comp, "Styled", LayerSource::Text, (comp.width, comp.height), None);
    layer.switches.motion_blur = true;
    let mut ids = Ids(&mut project.next_id);
    let mut position = build::text_anim_props(&mut ids, "position", false);
    position[0].keys = vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(FrameRate::FPS_30.tick_of(2), Value::Vec3([13.25, 5.75, 0.0]))];
    let animator = build::text_animator(&mut ids, "Slide", position);
    layer.props.group_mut("text/animators").unwrap().children.push(animator.into());
    let r = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&project, id, &comp, FrameRate::FPS_30.tick_of(1));
    let cache = crate::LayerCache::default();
    let mut cached = Renderer::new(&project, &NoFootage, RenderOpts::default());
    cached.cache = Some(&cache);
    let mut previous = None;
    for stroke_over_fill in [false, true] {
        let mut doc = TextDoc { text: "Ink".into(), size: 110.0, apply_stroke: true, stroke_width: 5.0, stroke_over_fill, ..Default::default() };
        doc.apply_style(1..2, |s| s.fill = [0.8, 0.2, 0.1, 1.0]);
        layer.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
        let times = r.content_times(&ctx, &layer).unwrap();
        let prepare = |t| {
            let at = ctx.at(t);
            crate::text::prepare_in(&at, &layer, r.raster_scale(&at, &layer), r.raster_clip(&at, &layer))
        };
        let samples: Vec<_> = times.iter().map(|&t| prepare(t).text_sample(true, Some(&cache), true)).collect();
        assert!(samples.iter().all(|s| matches!(s.source, Source::Deferred(_))));
        assert_ne!(samples[0].window.offset, samples[1].window.offset);
        assert!(matches!(prepare(times[0]).text_sample(true, None, false).source, Source::Ready(_)));
        let expected = eager(&r, &ctx, &layer, &times);
        if let Some(before) = previous {
            assert!(cache.stats().entries > 0, "the edit should encounter a warm glyph cache");
            assert!(expected.img.data != before, "stroke order must visibly change the reference");
        }
        previous = Some(expected.img.data.clone());
        identical(cached.accumulate_samples(&ctx, &layer, samples).unwrap(), expected);
    }
}

#[test]
fn variable_title_keeps_small_and_overbudget_samples_eager() {
    let (mut project, id, comp) = scene();
    let mut layer = build::layer(&mut project, &comp, "Axes", LayerSource::Text, (comp.width, comp.height), None);
    let doc = TextDoc { text: "Axis".into(), size: 110.0, variations: vec![("wght".into(), 550.0)], ..Default::default() };
    layer.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
    let ctx = EvalCtx::new(&project, id, &comp, Tick::ZERO);
    let prepare = |scale| crate::text::prepare_in(&ctx, &layer, scale, None);
    assert!(matches!(prepare(0.1).text_sample(true, None, true).source, Source::Ready(_)));
    assert!(matches!(prepare(1.0).text_sample(true, None, false).source, Source::Ready(_)));
    let deferred = prepare(1.0).text_sample(true, None, true);
    assert!(matches!(deferred.source, Source::Deferred(_)));

    // Same ink, but excess capacity in just one outline exceeds the budget.
    let mut heavy = prepare(1.0);
    let [w, h] = heavy.window.size;
    let path = &mut heavy.art.as_mut().unwrap().glyphs[0].local;
    let mut elements = std::mem::take(path).into_elements();
    elements.reserve((w * h) as usize);
    *path = kurbo::BezPath::from_vec(elements);
    let ready = heavy.text_sample(true, None, true);
    assert!(matches!(ready.source, Source::Ready(_)));
    identical(deferred.render(None), ready.render(None));
}
