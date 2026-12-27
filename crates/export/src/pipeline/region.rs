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
fn strict_styled_movie_consumes_the_finished_float_image_without_a_byte_canvas() {
    use crate::encode::ByteSurface;
    use effectcraft_project::styles;

    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    project.settings.gpu_acceleration = true;
    let mut next = project.next_id;
    let comp = project.comp_mut(id).unwrap();
    comp.width = 130;
    comp.height = 74;
    styles::add_style(&mut comp.layers[0], &mut build::Ids(&mut next), "dropShadow", &comp.global_light, true).unwrap();
    project.next_id = next;
    let settings = RenderSettings::default();
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let choice = Mutex::new(Some(Backend::Cpu));
    let mut job = job(&project, id, &settings, &output);
    job.options.strict_footage = true;
    job.accel = Some(&super::tests::NoAccel);
    job.options.renderer = Some(&choice);
    let mut cx = Cx::new(&job);
    cx.cpu_sink = false;
    cx.hevc_rows = Default::default();
    cx.exact_holds = false;
    cx.sparse_tiles = false;
    let comp = cx.comp().unwrap();
    let (w, h) = (comp.width, comp.height);
    let r = cx.part_renderer(comp, w, h).unwrap();
    let rgba = r.comp_frame_cpu_packed(id, Tick::ZERO, Pack::Over(comp.background));
    for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
        let to = Yuv420::from(codes);
        let expected = to.convert(&rgba, w as usize, h as usize);
        let actual = cx.reference_420(&r, comp, Tick::ZERO, to).expect("float reference should not stage RGBA");
        assert_eq!(actual, expected);
        let input = Input::Yuv420(to);
        let frames = block_on(cx.movie_frames(comp, vec![0], &Held::new(), (Channels::Rgb, w, h), input));
        assert!(matches!(frames[0].as_ref(), Pixels::Yuv420(mode, p) if *mode == to && *p == expected));
    }
    for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
        let input = Input::ByteSurface(layout);
        let Pixels::ByteSurface(_, expected) = input.of_rgba8(rgba.clone(), w, h) else { panic!("expected surface") };
        let frames = block_on(cx.movie_frames(comp, vec![0], &Held::new(), (Channels::Rgb, w, h), input));
        assert!(matches!(frames[0].as_ref(), Pixels::ByteSurface(mode, bytes) if *mode == layout && *bytes == expected));
    }
    let alpha = Pack::Straight;
    let declined = cx.packed_with(&r, Tick::ZERO, alpha, |_| Some(()), |_, _| Some(()));
    assert_eq!(declined, Err(r.comp_frame_cpu_packed(id, Tick::ZERO, alpha)));

    // Software HEVC can additionally offer deferred byte rows. A float
    // fallback must not count as a successful deferred draw in the report.
    cx.admit_hevc_rows(comp, (w, h));
    let to = Yuv420::default();
    let actual = cx.reference_420(&r, comp, Tick::ZERO, to).unwrap();
    assert_eq!(actual, to.convert(&rgba, w as usize, h as usize));
    assert_eq!(cx.packed_row_frames.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn short_cpu_export_uses_eligible_crops_unless_disabled() {
    let (mut project, id) = artwork();
    project.comp_mut(id).unwrap().work_area = (Tick::ZERO, FrameRate::FPS_25.tick_of(7));
    let crop = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    let settings = RenderSettings::default();
    let enabled = !cfg!(target_arch = "wasm32")
        && std::env::var_os("EFFECTCRAFT_TESSERA_CROP").or_else(|| std::env::var_os("EFFECTCRAFT_TESSERA")).is_none_or(|v| v == "1");
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        project.settings.bit_depth = depth;
        let job = job(&project, id, &settings, &output);
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        assert!(settings.frame_count(comp) < PROBE_MIN_JOB);
        let sample = block_on(cx.render_sample(comp, 3, crate::JobRenderer::Cpu));
        assert_eq!(matches!(sample, Sample::Cropped { .. }), enabled, "{depth:?}");
    }
}

#[test]
fn short_cpu_stencil_export_keeps_odd_field_crops_and_movie_planes() {
    use effectcraft_color::BlendMode;

    let (mut project, id) = artwork();
    let solid = Solid { width: 97, height: 73, color: [0.9, 0.25, 0.42], pixel_aspect: 1.0 };
    let item = project.add_item("Backdrop", Label::Red, None, ItemKind::Solid(solid));
    let layout = project.comp(id).unwrap().clone();
    let backdrop = build::layer(&mut project, &layout, "Backdrop", LayerSource::Solid { item }, (97, 73), None);
    let comp = project.comp_mut(id).unwrap();
    comp.layers.push(backdrop);
    comp.enable_motion_blur = true;
    comp.shutter_angle = 270.0;
    comp.work_area = (Tick::ZERO, FrameRate::FPS_25.tick_of(7));
    let crop = Crop { enabled: true, top: 13, left: 17, right: 47, bottom: 39, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    for (depth, mode, moving) in [
        (BitDepth::Bpc8, BlendMode::StencilAlpha, true),
        (BitDepth::Bpc16, BlendMode::StencilLuma, true),
        (BitDepth::Bpc32, BlendMode::SilhouetteAlpha, true),
        (BitDepth::Bpc32, BlendMode::SilhouetteLuma, true),
        (BitDepth::Bpc16, BlendMode::StencilAlpha, false),
        (BitDepth::Bpc8, BlendMode::DancingDissolve, true),
    ] {
        project.settings.bit_depth = depth;
        let bar = &mut project.comp_mut(id).unwrap().layers[0];
        bar.blend_mode = mode;
        bar.switches.motion_blur = moving;
        let settings = RenderSettings { field_render: FieldRender::LowerFirst, ..Default::default() };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        assert!(settings.frame_count(comp) < PROBE_MIN_JOB);
        let expected = full.frame(full.comp().unwrap(), 3);
        let Sample::Cropped { img, .. } = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("crop declined for {mode:?}") };
        assert!(expected.data.iter().any(|p| p[3] > 0.0));
        assert_eq!(img, expected, "{depth:?} {mode:?}");
        let (w, h) = output.output_size(comp, &settings);
        let (input, bits) = if depth == BitDepth::Bpc8 { (Input::Yuv420(Yuv420::default()), 8) } else { (Input::Main10 { share_with_gop: false }, 10) };
        let reference = input.pack(&full, comp, &expected, Channels::Rgb, w, h);
        let packed = clipped.cpu_sink_frames(comp, vec![3], (w, h), input);
        assert_eq!(packed[0].planes(bits, w, h).unwrap(), reference.planes(bits, w, h).unwrap());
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
        let sample = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu));
        let Sample::Cropped { img, visible } = &sample else { panic!("crop declined") };
        assert_eq!(*visible, (expected.width, expected.height));
        let source = full.ladder_source(full.comp().unwrap(), 3).unwrap();
        assert!(img == &source, "the plane writer needs the original crop before resizing");
        let actual = sample.finish(&clipped);
        assert!(expected.data.iter().any(|p| p[3] > 0.0 && p[3] < 1.0));
        assert!(actual == expected, "{depth:?} {field_render:?} {resize:?}");
        let (input, bits) = if depth == BitDepth::Bpc8 { (Input::Yuv420(Yuv420::default()), 8) } else { (Input::Main10 { share_with_gop: false }, 10) };
        // A ladder must share the original crop, even when its leader
        // resizes to a different aspect ratio before encoding.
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
        let sample = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu));
        let Sample::Cropped { visible, .. } = &sample else { panic!("declined {edges:?}") };
        assert_eq!(*visible, (w, h));
        let actual = sample.finish(&clipped);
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
            if !resize.enabled || resize.quality == ResizeQuality::High {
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

        // The odd canvas origin changes chroma phase. Surface patches
        // must align to the delivered rectangle, including at both edges.
        for layout in [crate::encode::ByteSurface::Nv12, crate::encode::ByteSurface::P010Le] {
            if layout.byte_len(w, h).is_none() {
                continue;
            }
            let input = Input::ByteSurface(layout);
            let held = Held { certify: false, ..Held::new() };
            let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, (Channels::Rgb, w, h), input));
            let mut frames = batch(vec![0]);
            frames.extend(batch(vec![1, 2, 3]));
            frames.extend(batch(vec![4, 5]));
            assert_eq!(frames.len(), 6);
            assert!(Arc::ptr_eq(&frames[0], &frames[1]), "off-crop movement must keep the surface");
            for (k, frame) in frames.iter().enumerate() {
                let image = full.frame(full.comp().unwrap(), k as u64);
                let expected = input.pack(&full, full.comp().unwrap(), &image, Channels::Rgb, w, h);
                let (Pixels::ByteSurface(mode, bytes), Pixels::ByteSurface(_, reference)) = (frame.as_ref(), expected) else { panic!() };
                assert_eq!(*mode, layout);
                assert_eq!(bytes, &reference, "{format:?} {layout:?} frame {k}");
            }
        }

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
    let reference = crop(canvas.clone(), -3, -1, 102, 156);
    let bg = [0.23, 0.67, 0.11];
    let source = Source { img: &reference, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
    for (w, h) in [(37usize, 21usize), (38, 22)] {
        let actual = window.main10(&compact, bg, Resize::default(), (37, 21), (w as u32, h as u32)).unwrap();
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
        let Sample::Cropped { img: actual, .. } = block_on(clipped.render_sample(comp, 3, crate::JobRenderer::Cpu)) else { panic!("grade declined") };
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
    let spatial = effectcraft_effects::registry().iter().map(|s| s.id).filter(|id| id.starts_with("ec.blur.") || id.contains("glow") || id.contains("displac"));
    for effect in spatial.chain(["ec.time.echo", "unknown.effect"]) {
        let (project, id) = graded_artwork(effect, true);
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        assert!(cx.clip_output(&mut cx.renderer_on(crate::JobRenderer::Cpu)).is_none(), "{effect}");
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

#[test]
fn signed_grade_filters_virtual_margins_and_preserves_the_box_fallback() {
    let (mut project, id) = graded_artwork("ec.stylize.glow", false);
    project.settings.bit_depth = BitDepth::Bpc32;
    let settings = RenderSettings { field_render: FieldRender::UpperFirst, ..Default::default() };
    let crop = Crop { enabled: true, top: -1, left: -1, bottom: 39, right: 54, ..Default::default() };
    for (width, direct) in [(35, true), (9, false)] {
        let resize = Resize { enabled: true, width, lock_aspect: true, quality: ResizeQuality::High, ..Default::default() };
        let output = OutputModule { crop, resize, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let mut full = Cx::new(&job);
        full.clip_crop = false;
        let mut clipped = Cx::new(&job);
        clipped.clip_crop = true;
        let comp = clipped.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let visible = output.frame_size(comp.width, comp.height, 1.0);
        let staged = full.ladder_source(full.comp().unwrap(), 3).unwrap();
        let image = full.resize_cropped(staged, visible.0, visible.1);
        let input = Input::Main10 { share_with_gop: false };
        let expected = input.pack(&full, comp, &image, Channels::Rgb, w, h);
        let actual = match clipped.cpu_sink_sample(comp, 3, crate::JobRenderer::Cpu, (w, h), input) {
            Ok(pixels) if direct => pixels,
            Err(sample @ Sample::Cropped { .. }) if !direct => {
                let fallback = sample.finish(&clipped);
                assert!(fallback == image);
                input.pack(&clipped, comp, &fallback, Channels::Rgb, w, h)
            }
            _ => panic!("unexpected Main10 crop admission at {width}"),
        };
        assert_eq!(actual.planes(10, w, h).unwrap(), expected.planes(10, w, h).unwrap());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deep_geometry_reaches_serial_and_gop_writers_without_enabling_the_byte_sink() {
    use effectcraft_project::render_queue::CodecProfile;
    use std::sync::atomic::Ordering;

    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc32;
    let settings = RenderSettings { field_render: FieldRender::LowerFirst, ..Default::default() };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.profile = CodecProfile::Main10;
    output.crop = Crop { enabled: true, top: 13, left: -1, right: 55, bottom: 39, ..Default::default() };
    output.resize = Resize { enabled: true, width: 31, height: 17, lock_aspect: false, quality: ResizeQuality::High };
    let job = job(&project, id, &settings, &output);
    let mut staged = Cx::with_sink_setting(&job, Some(false));
    staged.clip_crop = false;
    let comp = staged.comp().unwrap();
    let (w, h) = output.output_size(comp, &settings);
    let size = (Channels::Rgb, w, h);
    let input = Input::Main10 { share_with_gop: false };
    let reference = block_on(staged.movie_frames(comp, vec![3], &Held::new(), size, input));
    assert_eq!(staged.main10_packs.load(Ordering::Relaxed), 0);
    let expected = reference[0].planes(10, w, h).unwrap();
    for clip in [false, true] {
        let mut cx = Cx::with_sink_setting(&job, None);
        cx.clip_crop = clip;
        assert!(!cx.use_cpu_sink(Channels::Rgb, Input::Yuv420(Yuv420::default())));
        assert!(!cx.use_cpu_sink(Channels::Alpha, input));
        let comp = cx.comp().unwrap();
        let serial = block_on(cx.movie_frames(comp, vec![3], &Held::new(), size, input));
        assert_eq!(serial[0].planes(10, w, h).unwrap(), expected);
        let gop = block_on(cx.gop_frames(comp, vec![3], size, Input::Main10 { share_with_gop: true }, true));
        let Pixels::Hevc10(p) = &gop[0] else { panic!("GOP lost shared Main10 planes") };
        let Frame420::Bits10(want) = expected.as_ref() else { panic!("expected ten-bit reference") };
        assert_eq!(p.as_ref(), want);
        assert_eq!(cx.main10_packs.load(Ordering::Relaxed), 2);
    }
}

#[test]
fn split_damage_erases_the_old_pose_and_matches_full_planes_across_batches() {
    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let comp = project.comp_mut(id).unwrap();
    comp.width = 768;
    comp.height = 512;
    let rate = FrameRate::FPS_25;
    comp.layers[0].props.prop_mut("transform/position").unwrap().keys = [(31.5, 61.0), (601.5, 319.0), (607.5, 323.0), (21.5, 39.0), (750.5, 491.0)]
        .into_iter()
        .enumerate()
        .map(|(k, (x, y))| Keyframe::new(rate.tick_of(k as i64), Value::Vec3([x, y, 0.0])))
        .collect();
    let settings = RenderSettings::default();
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let mut job = job(&project, id, &settings, &output);
    job.options.strict_footage = true;
    let mut cx = Cx::new(&job);
    cx.exact_holds = false;
    cx.sparse_tiles = false;
    cx.split_damage = true;
    let comp = cx.comp().unwrap();
    let (w, h) = (comp.width, comp.height);
    let r = cx.part_renderer(comp, w, h).unwrap();
    let plan = |k| r.split_damage(id, rate.tick_of(k), rate.tick_of(k + 1), &DrawnRects::default());
    let (Damage::Rect(full), Some([a, b])) = plan(0) else { panic!("missing separated damage") };
    assert!(a.x1 <= b.x0 || a.y1 <= b.y0);
    let area = |r: PxRect| (r.x1 - r.x0) * (r.y1 - r.y0);
    assert!(area(a) + area(b) < area(full));
    assert!(plan(1).1.is_none(), "adjacent poses should stay together");
    assert!(matches!(plan(3), (Damage::Whole, Some(_))), "a wide jump needs both footprints");
    let packed = |k| r.comp_frame_cpu_packed(id, rate.tick_of(k), Pack::Straight);
    let before = packed(0);
    let after = packed(1);
    let parts = [a, b].map(|rect| (rect, r.comp_region_packed(id, rate.tick_of(1), rect, Pack::Straight)));
    assert_ne!(before, after);
    assert_eq!(before.patched_parts(parts.into(), w).unwrap(), after);

    for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
        let input = Input::Yuv420(codes.into());
        let held = Held::new();
        let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, (Channels::Rgb, w, h), input));
        let mut frames = batch(vec![0]);
        frames.extend(batch(vec![1, 2]));
        frames.extend(batch(vec![3, 4]));
        assert_eq!(frames.len(), 5);
        for (k, frame) in frames.iter().enumerate() {
            let image = cx.frame(comp, k as u64);
            let expected = input.pack(&cx, comp, &image, Channels::Rgb, w, h);
            let bits = if codes == Codes420::Ten { 10 } else { 8 };
            assert_eq!(frame.planes(bits, w, h).unwrap(), expected.planes(bits, w, h).unwrap(), "{codes:?} frame {k}");
        }
    }
}

#[test]
fn four_moving_rows_patch_the_previous_picture_as_one_transition() {
    let mut project = Project::default();
    project.settings.bit_depth = BitDepth::Bpc8;
    let rate = FrameRate::FPS_25;
    let (w, h) = (768, 512);
    let mut comp = Comp::new(w, h, rate, rate.tick_of(10));
    let solid = Solid { width: 24, height: 18, color: [0.2, 0.7, 1.0], pixel_aspect: 1.0 };
    let item = project.add_item("Ink", Label::Red, None, ItemKind::Solid(solid));
    for i in 0..40 {
        let x = 40.5 + f64::from(i % 10) * 64.0;
        let y = 45.0 + f64::from(i / 10) * 110.0;
        let mut bar = build::layer(&mut project, &comp, "Bar", LayerSource::Solid { item }, (24, 18), None);
        bar.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([x, y, 0.0])), Keyframe::new(rate.tick_of(1), Value::Vec3([x + 5.0, y + 1.0, 0.0]))];
        comp.layers.push(bar);
    }
    let id = project.add_item("Rows", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings::default();
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let mut job = job(&project, id, &settings, &output);
    job.options.strict_footage = true;
    let mut cx = Cx::new(&job);
    cx.exact_holds = false;
    cx.sparse_tiles = false;
    cx.split_damage = false;
    cx.damage_bands = true;
    let comp = cx.comp().unwrap();
    let r = cx.part_renderer(comp, w, h).unwrap();
    let plan = r.damage_regions(id, Tick::ZERO, rate.tick_of(1), &DrawnRects::default());
    assert!(plan.pair.is_none());
    assert_eq!(r.damage_bands(id, &plan).unwrap().len(), 4);
    let input = Input::Yuv420(Codes420::Eight.into());
    let frames = block_on(cx.movie_frames(comp, vec![0, 1], &Held::new(), (Channels::Rgb, w, h), input));
    let expected = input.pack(&cx, comp, &cx.frame(comp, 1), Channels::Rgb, w, h);
    assert_ne!(frames[0].planes(8, w, h).unwrap(), frames[1].planes(8, w, h).unwrap());
    assert_eq!(frames[1].planes(8, w, h).unwrap(), expected.planes(8, w, h).unwrap());
}

#[test]
fn sparse_identity_requires_every_packed_row_and_alpha_in_the_last_clip() {
    let bytes: Vec<u8> = (0..128).collect();
    let a = PxRect { x0: 1, y0: 0, x1: 3, y1: 2 };
    let b = PxRect { x0: 6, y0: 2, x1: 8, y1: 4 };
    let first = [&bytes[4..12], &bytes[36..44]].concat();
    let mut second = [&bytes[88..96], &bytes[120..128]].concat();
    let old = Pixels::Rgba(bytes);
    assert!(Drawn::Part(a, first.clone()).unchanged(&old, 8, 4));
    assert!(!Drawn::Part(a, first[..8].to_vec()).unchanged(&old, 8, 4));
    let both = |part| Drawn::Parts(vec![(a, first.clone()), (b, part)]);
    assert!(both(second.clone()).unchanged(&old, 8, 4));
    second[15] ^= 1;
    assert!(!both(second).unchanged(&old, 8, 4));
}

#[test]
fn a_moving_black_mark_holds_over_black_but_not_with_alpha() {
    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let item = project.add_item("Black", Label::Red, None, ItemKind::Solid(Solid { width: 13, height: 32, color: [0.0; 3], pixel_aspect: 1.0 }));
    let comp = project.comp_mut(id).unwrap();
    comp.background = [0.0; 3];
    comp.layers[0].source = LayerSource::Solid { item };
    let settings = RenderSettings::default();
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let mut job = job(&project, id, &settings, &output);
    job.options.strict_footage = true;
    let mut cx = Cx::new(&job);
    cx.covered_holds = false;
    cx.sparse_tiles = false;
    cx.exact_holds = false;
    let comp = cx.comp().unwrap();
    assert_eq!(cx.runs(comp, &[0, 1]).len(), 2);
    for channels in [Channels::Rgb, Channels::Rgba] {
        let size = (channels, comp.width, comp.height);
        let frames = block_on(cx.movie_frames(comp, vec![0, 1], &Held::new(), size, Input::Rgba8));
        assert_eq!(Arc::ptr_eq(&frames[0], &frames[1]), channels == Channels::Rgb);
        for (k, actual) in frames.iter().enumerate() {
            let expected = Input::Rgba8.pack(&cx, comp, &cx.frame(comp, k as u64), channels, comp.width, comp.height);
            assert_eq!(actual.packed_rgba().unwrap(), expected.packed_rgba().unwrap());
        }
    }
}
