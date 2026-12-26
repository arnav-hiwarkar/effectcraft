//! Compare against drawing the entire canvas and cropping after weaving.

use super::*;
use effectcraft_color::Label;
use effectcraft_project::render_queue::{Crop, RenderSettings, Resize};
use effectcraft_project::{ItemId, ItemKind, Keyframe, LayerSource, Solid, Value, build};
use effectcraft_render::NoFootage;
use effectcraft_render::passes::block_on;
use effectcraft_time::FrameRate;

fn artwork() -> (Project, ItemId) {
    let mut p = Project::default();
    let rate = FrameRate::FPS_25;
    let mut comp = Comp::new(97, 73, rate, rate.tick_of(20));
    comp.background = [0.15, 0.02, 0.31];
    let solid = Solid { width: 13, height: 32, color: [0.2, 0.7, 1.0], pixel_aspect: 1.0 };
    let item = p.add_item("Ink", Label::Red, None, ItemKind::Solid(solid));
    let mut bar = build::layer(&mut p, &comp, "Bar", LayerSource::Solid { item }, (13, 32), None);
    bar.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([20.0, 23.5, 0.0])), Keyframe::new(rate.tick_of(8), Value::Vec3([60.0, 23.5, 0.0]))];
    bar.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(33.0);
    bar.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([67.0, 145.0, 100.0]);
    bar.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
    comp.layers.push(bar);
    let id = p.add_item("Moving bar", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, id)
}

fn job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule) -> Job<'a> {
    Job {
        project,
        comp,
        settings,
        output,
        path: "crop.mp4",
        expr: None,
        footage: &NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: Default::default(),
    }
}

#[test]
fn rotated_odd_crop_agrees_with_full_canvas_before_and_after_packing() {
    let (mut project, id) = artwork();
    let edges = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let roi = Crop { enabled: true, use_roi: true, roi: Some([17.0, 13.0, 33.0, 21.0]), ..Default::default() };
    let resize = |quality| Resize { enabled: true, width: 11, height: 29, lock_aspect: false, quality };
    for (depth, field_render, crop, resolution, resize) in [
        (BitDepth::Bpc8, FieldRender::Off, edges, 1.0, Resize::default()),
        (BitDepth::Bpc8, FieldRender::UpperFirst, roi, 1.0, resize(ResizeQuality::Low)),
        (BitDepth::Bpc32, FieldRender::LowerFirst, edges, 1.0, resize(ResizeQuality::High)),
        (BitDepth::Bpc32, FieldRender::UpperFirst, roi, 0.5, Resize::default()),
    ] {
        project.settings.bit_depth = depth;
        let settings = RenderSettings { field_render, resolution, ..Default::default() };
        let output = OutputModule { crop, resize, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let expected = full.frame(full.comp().unwrap(), 3);
        let Sample::Output(actual) = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("crop declined") };
        assert!(expected.data.iter().any(|p| p[3] > 0.0 && p[3] < 1.0));
        assert!(actual == expected, "{depth:?} {field_render:?} {resize:?}");
        let (input, bits) = if depth == BitDepth::Bpc8 { (Input::Yuv420(Yuv420::default()), 8) } else { (Input::Main10 { share_with_gop: false }, 10) };
        // A ladder must share the original crop, even when its leader
        // resizes to a different aspect ratio before encoding.
        let source = full.ladder_source(full.comp().unwrap(), 3).unwrap();
        let shared = clipped.ladder_source(comp, 3).unwrap();
        assert!(shared == source, "ladder crop changed with clipping");
        assert!(clipped.resize_cropped(shared, expected.width, expected.height) == expected);
        let reference = input.pack(&full, comp, &expected, Channels::Rgb, w, h);
        let packed = clipped.cpu_sink_frames(comp, vec![3], (w, h), input);
        assert_eq!(packed[0].planes(bits, w, h).unwrap(), reference.planes(bits, w, h).unwrap());
    }
}

#[test]
fn padding_and_adjustment_layers_keep_full_canvas_sampling() {
    let (mut project, id) = artwork();
    let settings = RenderSettings::default();
    for adjustment in [false, true] {
        project.comp_mut(id).unwrap().layers[0].switches.adjustment = adjustment;
        let crop = Crop { enabled: true, top: 13, left: if adjustment { 1 } else { -1 }, right: 65, bottom: 39, ..Default::default() };
        let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::PngSequence) };
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        let sample = block_on(cx.render_sample(cx.comp().unwrap(), 3, crate::JobRenderer::Cpu));
        assert!(matches!(sample, Sample::Full(_)));
    }
}

fn graded_artwork(middle: &str, enabled: bool) -> (Project, ItemId) {
    let (mut p, id) = artwork();
    let comp = p.comp(id).unwrap().clone();
    let solid = Solid { width: 97, height: 73, color: [1.0; 3], pixel_aspect: 1.0 };
    let item = p.add_item("Grade", Label::Red, None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut p, &comp, "Grade", LayerSource::Solid { item }, (97, 73), None);
    layer.switches.adjustment = true;
    layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(71.0);
    for (i, effect) in ["ec.channel.invert", middle, "ec.color.exposure"].into_iter().enumerate() {
        let mut ids = build::Ids(&mut p.next_id);
        let mut group = if effect == "unknown.effect" {
            let mut g = ids.group(effect, effect);
            g.kind = effectcraft_project::GroupKind::Effect { effect: effect.into() };
            g
        } else {
            let spec = effectcraft_effects::find(effect).unwrap();
            effectcraft_effects::instantiate(spec, &mut ids, spec.name, [97.0, 73.0])
        };
        group.enabled = i != 1 || enabled;
        if i == 2 {
            group.prop_mut("master/exposure").unwrap().value = Value::Scalar(0.53);
        }
        layer.props.sub_mut("effects").unwrap().children.push(group.into());
    }
    p.comp_mut(id).unwrap().layers.insert(0, layer);
    (p, id)
}

#[test]
fn clipped_grade_preserves_odd_field_order_alpha_and_packed_planes() {
    let (mut project, id) = graded_artwork("ec.stylize.glow", false);
    let crop = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    for (depth, field_render, input, bits) in [
        (BitDepth::Bpc8, FieldRender::UpperFirst, Input::Yuv420(Yuv420::default()), 8),
        (BitDepth::Bpc32, FieldRender::LowerFirst, Input::Main10 { share_with_gop: false }, 10),
    ] {
        project.settings.bit_depth = depth;
        let settings = RenderSettings { field_render, ..Default::default() };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        let expected = full.frame(comp, 3);
        let Sample::Output(actual) = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("grade declined") };
        assert!(expected.data.iter().any(|p| p[3] > 0.0 && p[3] < 1.0));
        assert!(actual == expected, "{depth:?} {field_render:?}");
        let (w, h) = output.output_size(comp, &settings);
        let reference = input.pack(&full, comp, &expected, Channels::Rgb, w, h);
        let packed = clipped.cpu_sink_frames(comp, vec![3], (w, h), input);
        assert_eq!(packed[0].planes(bits, w, h).unwrap(), reference.planes(bits, w, h).unwrap());
    }
}

#[test]
fn a_spatial_step_between_grades_never_reads_a_clipped_backdrop() {
    let settings = RenderSettings::default();
    let crop = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    let spatial = effectcraft_effects::registry()
        .iter()
        .map(|s| s.id)
        .filter(|id| id.starts_with("ec.blur.") || id.contains("glow") || id.contains("displac"));
    for effect in spatial.chain(["ec.time.echo", "unknown.effect"]) {
        let (project, id) = graded_artwork(effect, true);
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        assert!(cx.clip_output(&mut cx.renderer_on(crate::JobRenderer::Cpu)).is_none(), "{effect}");
    }
}

#[test]
fn zero_radius_on_the_first_field_does_not_clip_the_second_fields_blur() {
    let (mut project, id) = graded_artwork("ec.blur.gaussian", true);
    let settings = RenderSettings { field_render: FieldRender::LowerFirst, ..Default::default() };
    let FrameSample::Fields { first, second, .. } = settings.sample(project.comp(id).unwrap(), 3) else { panic!() };
    let effects = project.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap();
    let effectcraft_project::Node::Group(blur) = &mut effects.children[1] else { panic!() };
    blur.prop_mut("blurriness").unwrap().keys = vec![Keyframe::new(first, Value::Scalar(0.0)), Keyframe::new(second, Value::Scalar(24.0))];
    let crop = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    let job = job(&project, id, &settings, &output);
    let mut cx = Cx::new(&job);
    cx.clip_crop = true;
    let sample = block_on(cx.render_sample(cx.comp().unwrap(), 3, crate::JobRenderer::Cpu));
    assert!(matches!(sample, Sample::Full(_)));
}
