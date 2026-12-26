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

/// The provider is hidden, moving and only partly inside the crop. The fill
/// spans the whole canvas so its uncut isolation uses the large-image path.
fn matte_artwork() -> (Project, ItemId) {
    use effectcraft_project::{MatteKind, TrackMatte};

    let (mut project, id) = artwork();
    let comp = project.comp(id).unwrap().clone();
    let solid = Solid { width: 97, height: 73, color: [0.91, 0.12, 0.55], pixel_aspect: 1.0 };
    let item = project.add_item("Fill", Label::Red, None, ItemKind::Solid(solid));
    let mut fill = build::layer(&mut project, &comp, "Fill", LayerSource::Solid { item }, (97, 73), None);
    fill.track_matte = Some(TrackMatte { layer: comp.layers[0].id, kind: MatteKind::Alpha });
    fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(74.0);
    fill.switches.motion_blur = true;
    fill.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([42.0, 36.5, 0.0])), Keyframe::new(FrameRate::FPS_25.tick_of(8), Value::Vec3([55.0, 36.5, 0.0]))];
    let mut below = build::layer(&mut project, &comp, "Below", LayerSource::Solid { item }, (97, 73), None);
    below.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(42.0);
    let comp = project.comp_mut(id).unwrap();
    comp.enable_motion_blur = true;
    comp.layers[0].switches.video = false;
    comp.layers[0].switches.motion_blur = true;
    comp.layers.extend([fill, below]);
    (project, id)
}

#[test]
fn clipped_matte_matches_full_fields_premultiplied_alpha_and_main10() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::MatteKind;

    let (mut project, id) = matte_artwork();
    let crop = Crop { enabled: true, top: 13, left: 23, right: 47, bottom: 39, ..Default::default() };
    for (kind, depth, field_render, preserve, mode) in [
        (MatteKind::Alpha, BitDepth::Bpc8, FieldRender::Off, false, BlendMode::Normal),
        (MatteKind::Luma, BitDepth::Bpc16, FieldRender::UpperFirst, false, BlendMode::Normal),
        (MatteKind::AlphaInverted, BitDepth::Bpc32, FieldRender::LowerFirst, true, BlendMode::Screen),
        (MatteKind::LumaInverted, BitDepth::Bpc32, FieldRender::Off, false, BlendMode::Normal),
    ] {
        project.settings.bit_depth = depth;
        let layers = &mut project.comp_mut(id).unwrap().layers;
        layers[1].track_matte.as_mut().unwrap().kind = kind;
        layers[1].preserve_transparency = preserve;
        layers[1].blend_mode = mode;
        layers[2].switches.video = preserve;
        let settings = RenderSettings { field_render, ..Default::default() };
        let resize = Resize { enabled: preserve, width: 19, height: 31, lock_aspect: false, quality: ResizeQuality::High };
        let output = OutputModule { crop, resize, alpha_mode: AlphaMode::Premultiplied, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        let expected = full.frame(full.comp().unwrap(), 3);
        let Sample::Output(actual) = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("declined {kind:?}") };
        assert_eq!((actual.width, actual.height), (expected.width, expected.height));
        assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{kind:?}");
        let (w, h) = (actual.width, actual.height);
        let rgba = clipped.pixels(&actual, comp, Channels::Rgba, w, h);
        assert_eq!(rgba, full.pixels(&expected, comp, Channels::Rgba, w, h));
        assert!(rgba.chunks_exact(4).all(|p| p[..3].iter().all(|&c| c <= p[3])));
        assert!(rgba.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));
        assert!(rgba.chunks_exact(4).any(|p| p[3] != rgba[3]));
        if depth != BitDepth::Bpc8 {
            let still = |img: &Image| {
                crate::deep::Source { img, channels: Channels::Rgba, mode: AlphaMode::Premultiplied, bg: comp.background }.still(w, h).0
            };
            let deep = still(&actual);
            assert_eq!(deep, still(&expected));
            for pixel in deep.chunks_exact(8) {
                let sample = |i: usize| u16::from_ne_bytes([pixel[i], pixel[i + 1]]);
                assert!([0, 2, 4].into_iter().all(|i| sample(i) <= sample(6)));
            }
            let input = Input::Main10 { share_with_gop: false };
            let (w, h) = output.output_size(comp, &settings);
            let reference = input.pack(&full, comp, &expected, Channels::Rgb, w, h);
            let packed = clipped.cpu_sink_frames(comp, vec![3], (w, h), input);
            assert_eq!(packed[0].planes(10, w, h).unwrap(), reference.planes(10, w, h).unwrap());
        }
    }
}

#[test]
fn clipped_output_refuses_an_unsafe_hidden_provider_or_broken_matte_link() {
    let (mut project, id) = matte_artwork();
    let settings = RenderSettings::default();
    let crop = Crop { enabled: true, top: 13, left: 23, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::PngSequence) };
    for broken_link in [false, true] {
        let layers = &mut project.comp_mut(id).unwrap().layers;
        layers[0].switches.adjustment = !broken_link;
        if broken_link {
            layers[1].track_matte.as_mut().unwrap().layer = effectcraft_project::LayerId(u64::MAX);
        }
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        assert!(matches!(block_on(cx.render_sample(cx.comp().unwrap(), 3, crate::JobRenderer::Cpu)), Sample::Full(_)));
    }
}
