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

#[test]
fn cropped_damage_reuses_misses_and_repaints_both_edges_on_the_output_grid() {
    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let layer = &mut project.comp_mut(id).unwrap().layers[0];
    layer.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([32.0, 25.0, 100.0]);
    layer.props.prop_mut("transform/position").unwrap().keys = [4.0, 10.0, 35.0, 48.0, 65.0, 80.0]
        .into_iter()
        .enumerate()
        .map(|(k, x)| Keyframe::new(FrameRate::FPS_25.tick_of(k as i64), Value::Vec3([x, 26.5, 0.0])))
        .collect();
    let settings = RenderSettings::default();
    for format in [OutputFormat::Av1, OutputFormat::Hevc] {
        let crop = Crop { enabled: true, top: 13, left: 33, right: 31, bottom: 43, ..Default::default() };
        let output = OutputModule { crop, ..OutputModule::for_format(format) };
        let mut job = job(&project, id, &settings, &output);
        job.options.strict_footage = true;
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        cx.sparse_tiles = false;
        cx.exact_holds = false;
        let comp = cx.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        assert!(cx.draws_parts(comp, w, h));
        assert!(cx.part_renderer(comp, w, h).is_none());
        let view = cx.aperture(comp).unwrap();
        let edge = PxRect { x0: 64, y0: 28, x1: 70, y1: 34 };
        let Damage::Rect(local) = view.damage(Damage::Rect(edge)) else { panic!("missing corner") };
        assert_eq!((local.x0, local.y0, local.x1, local.y1), (30, 14, w, h));
        assert_eq!(view.canvas(local), PxRect { x0: 63, y0: 27, x1: 33 + w, y1: 13 + h });

        for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
            let input = Input::Yuv420(codes.into());
            let held = Held::new();
            let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, (Channels::Rgb, w, h), input));
            let mut frames = batch(vec![0]);
            frames.extend(batch(vec![1, 2, 3]));
            frames.extend(batch(vec![4, 5]));
            assert_eq!(frames.len(), 6);
            assert!(Arc::ptr_eq(&frames[0], &frames[1]), "both poses are outside the crop");
            let bits = if codes == Codes420::Ten { 10 } else { 8 };
            for (k, actual) in frames.iter().enumerate() {
                let image = full.frame(full.comp().unwrap(), k as u64);
                let expected = input.pack(&full, full.comp().unwrap(), &image, Channels::Rgb, w, h);
                assert_eq!(actual.planes(bits, w, h).unwrap(), expected.planes(bits, w, h).unwrap(), "{format:?} {codes:?} frame {k}");
            }
        }
    }
}

#[test]
fn a_cut_across_the_crop_reuses_transparency_but_skipped_frames_start_fresh() {
    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let layer = &mut project.comp_mut(id).unwrap().layers[0];
    layer.props.prop_mut("transform/position").unwrap().keys = [0.0, 95.0, 45.0, 95.0, 0.0]
        .into_iter()
        .enumerate()
        .map(|(k, x)| Keyframe::new(FrameRate::FPS_25.tick_of(k as i64), Value::Vec3([x, 26.5, 0.0])))
        .collect();
    let settings = RenderSettings::default();
    let crop = Crop { enabled: true, top: 13, left: 33, right: 31, bottom: 43, ..Default::default() };
    for (channels, alpha_mode) in [(Channels::Rgba, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Premultiplied), (Channels::Alpha, AlphaMode::Straight)] {
        let output = OutputModule { channels, alpha_mode, crop, ..OutputModule::for_format(OutputFormat::PngSequence) };
        let mut job = job(&project, id, &settings, &output);
        job.options.strict_footage = true;
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        let comp = cx.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let ks = vec![0, 1, 2, 4];
        let held = Held::<Vec<u8>>::new();
        let frames = block_on(cx.shared(comp, ks.clone(), &held, (channels, w, h), (), async |_| Vec::new()));
        assert_eq!(frames.len(), ks.len());
        assert!(Arc::ptr_eq(&frames[0], &frames[1]));
        assert_ne!(frames[1], frames[2]);
        for (actual, k) in frames.iter().zip(ks) {
            let image = full.frame(full.comp().unwrap(), k);
            assert_eq!(actual.as_ref(), &full.pixels(&image, comp, channels, w, h), "frame {k}");
        }
    }
}
