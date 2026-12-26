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
fn signed_deep_crop_weaves_source_rows_before_padding_and_packing() {
    use crate::deep::Source;

    let (mut project, id) = artwork();
    let resize = |quality| Resize { enabled: true, width: 35, height: 23, lock_aspect: false, quality };
    for (depth, field_render, edges, resize) in [
        (BitDepth::Bpc16, FieldRender::UpperFirst, (-1, -2, 39, 54), Resize::default()),
        (BitDepth::Bpc32, FieldRender::LowerFirst, (15, 22, 38, -2), Resize::default()),
        (BitDepth::Bpc32, FieldRender::UpperFirst, (13, 21, -1, 51), resize(ResizeQuality::High)),
        (BitDepth::Bpc16, FieldRender::Off, (-1, -2, 39, 54), resize(ResizeQuality::Low)),
    ] {
        let (top, left, bottom, right) = edges;
        project.settings.bit_depth = depth;
        let settings = RenderSettings { field_render, ..Default::default() };
        let crop = Crop { enabled: true, top, left, bottom, right, ..Default::default() };
        let output = OutputModule { crop, resize, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        // The unresized ladder source is an independent materialized crop
        // even when the full-frame sink supports an inline resize.
        let reference = full.ladder_source(full.comp().unwrap(), 3).unwrap();
        let shared = clipped.ladder_source(comp, 3).unwrap();
        assert!(shared == reference, "ladder {edges:?}");
        assert!(shared.data.iter().any(|p| p[3] > 0.0 && p[3] < 1.0));
        let (w, h) = output.frame_size(comp.width, comp.height, 1.0);
        let expected = full.resize_cropped(reference, w, h);
        let Sample::Output(actual) = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("declined {edges:?}") };
        assert_eq!((actual.width, actual.height), (w, h));
        for (a, b) in actual.data.iter().zip(&expected.data) {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "{depth:?} {field_render:?} {edges:?}");
        }
        for mode in [AlphaMode::Straight, AlphaMode::Premultiplied] {
            let bytes = |img: &Image| Source { img, channels: Channels::Rgba, mode, bg: comp.background }.still(w, h).0;
            assert_eq!(bytes(&actual), bytes(&expected), "{mode:?} {edges:?}");
        }
        let input = Input::Main10 { share_with_gop: false };
        for (cw, ch) in [(w, h), (w.next_multiple_of(2), h.next_multiple_of(2))] {
            let reference = input.pack(&full, comp, &expected, Channels::Rgb, cw, ch);
            let packed = clipped.cpu_sink_frames(comp, vec![3], (cw, ch), input);
            assert_eq!(packed[0].planes(10, cw, ch).unwrap(), reference.planes(10, cw, ch).unwrap(), "{edges:?}");
            if !resize.enabled {
                let shared = Input::Main10 { share_with_gop: true };
                let Ok(Pixels::Hevc10(planes)) = clipped.cpu_sink_sample(comp, 3, crate::JobRenderer::Cpu, (cw, ch), shared) else {
                    panic!("clipped Main10 fell back to float placement {edges:?}");
                };
                let Frame420::Bits10(expected) = reference.planes(10, cw, ch).unwrap().into_owned() else { panic!("wrong depth") };
                assert_eq!(&*planes, &expected);
            }
        }
    }
}

#[test]
fn odd_padding_keeps_hdr_and_tiny_alpha_until_background_composition() {
    use crate::deep::Source;

    let mut canvas = Image::filled(192, 120, [0.0, 1.0, 0.0, 1.0]);
    for y in 0..18 {
        for x in 0..36 {
            let a = [0.0, 1.0 / 65535.0, 0.375, 1.0][((x + 3 * y) % 4) as usize];
            canvas.set(x, y, [2.5 * a, 0.125 * a, 0.5 * a, a]);
        }
    }
    let window = crop_window::Window::new((192, 120), (-3, -1, 102, 156), BitDepth::Bpc32).unwrap();
    let compact = canvas.crop(0, 0, 36, 18);
    let reference = crop(&canvas, -3, -1, 102, 156);
    let bg = [0.23, 0.67, 0.11];
    let source = Source { img: &reference, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
    for (w, h) in [(37usize, 21usize), (38, 22)] {
        let actual = window.main10(&compact, bg, (w as u32, h as u32)).unwrap();
        let chroma = w.div_ceil(2) * h.div_ceil(2);
        let (mut y, mut u, mut v) = (vec![0; w * h], vec![0; chroma], vec![0; chroma]);
        source.pack::<2, 2>(w, &mut y, &mut u, &mut v);
        assert_eq!((actual.y, actual.u, actual.v), (y, u, v));
    }
    let placed = window.finish(compact);
    assert!(placed == reference);
}

#[test]
fn padded_regions_still_require_a_small_nonempty_local_draw() {
    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc32;
    let settings = RenderSettings::default();
    for (left, right, adjustment) in [(-1, 97, false), (36, 62, false), (-1, -2, false), (-1, 55, true)] {
        project.comp_mut(id).unwrap().layers[0].switches.adjustment = adjustment;
        let crop = Crop { enabled: true, top: 13, left, right, bottom: 39, ..Default::default() };
        let output = OutputModule { crop, ..Default::default() };
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        let sample = block_on(cx.render_sample(cx.comp().unwrap(), 3, crate::JobRenderer::Cpu));
        assert!(matches!(sample, Sample::Full(_)), "{crop:?} adjustment {adjustment}");
    }
}

#[test]
fn deep_master_crop_matches_materialized_fields_for_clipped_and_full_draws() {
    use craft_video::prores::ChromaFormat::{Yuv422, Yuv444};

    let (mut project, id) = artwork();
    let settings = RenderSettings { field_render: FieldRender::LowerFirst, ..Default::default() };
    let padded = Crop { enabled: true, top: 13, left: -1, right: 55, bottom: 39, ..Default::default() };
    let wide = Crop { enabled: true, top: 1, left: 3, bottom: 3, right: 5, ..Default::default() };
    for (depth, crop, channels, alpha_mode, chroma) in [
        (BitDepth::Bpc16, padded, Channels::Rgb, AlphaMode::Straight, Yuv422),
        (BitDepth::Bpc32, padded, Channels::Rgba, AlphaMode::Premultiplied, Yuv444),
        (BitDepth::Bpc32, wide, Channels::Rgba, AlphaMode::Straight, Yuv444),
        (BitDepth::Bpc16, wide, Channels::Alpha, AlphaMode::Straight, Yuv422),
    ] {
        project.settings.bit_depth = depth;
        let output = OutputModule { crop, channels, alpha_mode, ..OutputModule::for_format(OutputFormat::ProRes) };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        full.cpu_sink = false;
        let comp = full.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let input = Input::ProRes(chroma);
        let expected = input.pack(&full, comp, &full.frame(comp, 3), channels, w, h);
        let Pixels::ProRes(Ok(reference)) = expected else { panic!("expected deep master") };
        for clip in [false, true] {
            let mut direct = Cx::new(&job);
            direct.clip_crop = clip;
            direct.cpu_sink = true;
            direct.decide_as_kept(crate::JobRenderer::Cpu);
            assert!(direct.use_master_crop());
            let frames = block_on(direct.movie_frames(direct.comp().unwrap(), vec![3], &Held::new(), (channels, w, h), input));
            let Pixels::ProRes(Ok(actual)) = frames[0].as_ref() else { panic!("lost deep master") };
            assert_eq!((&actual.y, &actual.cb, &actual.cr, &actual.alpha), (&reference.y, &reference.cb, &reference.cr, &reference.alpha));
        }
    }
}
