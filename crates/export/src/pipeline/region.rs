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
    project.settings.gpu_acceleration = false;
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
        job.accel = Some(&super::tests::NoAccel);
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

        if w.is_multiple_of(2) && h.is_multiple_of(2) {
            use crate::encode::ByteSurface;
            // The hardware surface path is independent of general CPU clipping.
            let mut hardware = Cx::new(&job);
            hardware.clip_crop = false;
            hardware.surface_crop = true;
            hardware.sparse_tiles = false;
            hardware.exact_holds = false;
            let comp = hardware.comp().unwrap();
            for input in [
                Input::ByteSurface(ByteSurface::P010Le),
                Input::Surface { format: SurfaceFormat::Nv12 { dither: false }, lease: true },
            ] {
                let held = Held::new();
                let batch = |ks| block_on(hardware.movie_frames(comp, ks, &held, (Channels::Rgb, w, h), input));
                let mut frames = batch(vec![0]);
                frames.extend(batch(vec![1, 2, 3]));
                frames.extend(batch(vec![4, 5]));
                assert_eq!(frames.len(), 6);
                assert!(Arc::ptr_eq(&frames[0], &frames[1]), "off-crop motion repacked the surface");
                let layout = if matches!(input, Input::ByteSurface(_)) { ByteSurface::P010Le } else { ByteSurface::Nv12 };
                for (k, actual) in frames.iter().enumerate() {
                    let image = full.frame(full.comp().unwrap(), k as u64);
                    let expected = Input::ByteSurface(layout).pack(&full, full.comp().unwrap(), &image, Channels::Rgb, w, h);
                    let (Pixels::ByteSurface(kind, bytes), Pixels::ByteSurface(_, reference)) = (actual.as_ref(), expected) else {
                        panic!("expected a patchable byte surface")
                    };
                    assert_eq!(*kind, layout);
                    assert_eq!(*bytes, reference, "{layout:?} frame {k}");
                }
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
fn odd_byte_canvas_packs_moving_premultiplied_edges_and_transparent_extension_in_output_pairs() {
    use crate::encode::ByteSurface;

    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let settings = RenderSettings::default();
    for (top, left, bottom, right) in [(13, 17, 10, 10), (-3, -1, 26, 28), (25, 33, -2, -6), (1, 97, 22, -70)] {
        let crop = Crop { enabled: true, top, left, bottom, right, ..Default::default() };
        let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let size = output.output_size(comp, &settings);
        let mut full = cx.renderer_on(crate::JobRenderer::Cpu);
        full.cache = None;
        for k in [0, 3, 8] {
            let image = full.comp_frame_cpu(id, FrameRate::FPS_25.tick_of(k));
            let cropped = super::crop(image, top, left, bottom, right);
            assert_eq!(size, (cropped.width, cropped.height));
            for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
                let input = Input::ByteSurface(layout);
                let expected = input.of_rgba8(cropped.to_rgba8_over(comp.background), size.0, size.1);
                let Pixels::ByteSurface(_, bytes) = expected else { panic!("missing reference") };
                let direct = cx.cpu_sink_sample(comp, k as u64, crate::JobRenderer::Cpu, size, input);
                let Ok(Pixels::ByteSurface(actual, packed)) = direct else { panic!("expected direct crop rows") };
                assert_eq!(actual, layout);
                assert_eq!(packed, bytes, "{layout:?}, frame {k}, {crop:?}");
            }
        }
        assert!(cx.byte_crop_origin(comp, (size.0 + 2, size.1)).is_none());
    }
}

#[test]
fn a_small_crop_rejected_by_the_compositor_still_packs_byte_rows() {
    use crate::encode::ByteSurface;

    let (mut project, id) = artwork();
    project.settings.bit_depth = BitDepth::Bpc8;
    let comp = project.comp(id).unwrap().clone();
    let later = Comp::new(97, 73, FrameRate::FPS_25, comp.duration);
    let nested = project.add_item("Later", Label::Sandstone, None, ItemKind::Comp(later.into()));
    let mut layer = build::layer(&mut project, &comp, "Later", LayerSource::Comp { item: nested }, (97, 73), None);
    // A future nested layer prevents a whole-stack clip even on the current
    // frame, where all the visible artwork can be drawn into byte rows.
    layer.in_point = FrameRate::FPS_25.tick_of(8);
    project.comp_mut(id).unwrap().layers.push(layer);
    let settings = RenderSettings::default();
    let crop = Crop { enabled: true, top: 13, left: 17, right: 48, bottom: 40, ..Default::default() };
    let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
    let request = job(&project, id, &settings, &output);
    let mut cx = Cx::new(&request);
    cx.clip_crop = true;
    cx.cpu_sink = false;
    let comp = cx.comp().unwrap();
    let size = output.output_size(comp, &settings);
    let mut renderer = cx.renderer_on(crate::JobRenderer::Cpu);
    assert!(cx.clip_output(&mut renderer).is_none());
    let image = renderer.comp_frame_cpu(id, FrameRate::FPS_25.tick_of(3));
    let expected = image.crop(17, 13, size.0, size.1).to_rgba8_over(comp.background);
    for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
        let input = Input::ByteSurface(layout);
        let Ok(Pixels::ByteSurface(_, bytes)) = cx.cpu_sink_sample(comp, 3, crate::JobRenderer::Cpu, size, input) else {
            panic!("unavailable compositor clip suppressed byte rows")
        };
        let Pixels::ByteSurface(_, want) = input.of_rgba8(expected.clone(), size.0, size.1) else { panic!("expected surface") };
        assert_eq!(bytes, want);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn short_nested_movie_reads_only_final_pixels_and_weaves_a_declined_field() {
    use crate::encode::ByteSurface;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct Device {
        calls: AtomicUsize,
        ends: AtomicUsize,
        lose_second: bool,
    }
    impl effectcraft_render::Accelerator for Device {
        fn name(&self) -> String {
            "window".into()
        }
        fn comp_frame(&self, _: &Renderer, _: ItemId, _: Tick) -> Option<Image> {
            panic!("unexpected full transfer")
        }
        fn comp_frame_readback(&self, r: &Renderer, comp: ItemId, t: Tick, rect: PxRect) -> Option<Image> {
            assert!(r.opts.roi.is_none());
            self.calls.fetch_add(1, Relaxed);
            if !self.available() {
                return None;
            }
            let image = r.with_accel(None).comp_frame_cpu(comp, t);
            Some(image.crop(i64::from(rect.x0), i64::from(rect.y0), rect.x1 - rect.x0, rect.y1 - rect.y0))
        }
        fn frame_end(&self) {
            self.ends.fetch_add(1, Relaxed);
        }
        fn available(&self) -> bool {
            !self.lose_second || self.calls.load(Relaxed) < 2
        }
        fn supports_effect(&self, _: &str) -> bool {
            false
        }
        fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    let (mut project, inner) = artwork();
    project.settings.gpu_acceleration = true;
    let rate = FrameRate::FPS_25;
    let mut outer = Comp::new(97, 73, rate, rate.tick_of(6));
    let layer = build::layer(&mut project, &outer, "Nested", LayerSource::Comp { item: inner }, (97, 73), None);
    outer.layers.push(layer);
    let id = project.add_item("Short", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    for (depth, field_render, lose_second, left) in [
        (BitDepth::Bpc8, FieldRender::Off, false, 17),
        (BitDepth::Bpc16, FieldRender::LowerFirst, false, -3),
        (BitDepth::Bpc32, FieldRender::UpperFirst, true, 17),
    ] {
        project.settings.bit_depth = depth;
        let settings = RenderSettings { field_render, ..Default::default() };
        let crop = Crop { enabled: true, top: 13, left, right: 65 - left, bottom: 40, ..Default::default() };
        let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
        let device = Device { calls: AtomicUsize::new(0), ends: AtomicUsize::new(0), lose_second };
        let mut request = job(&project, id, &settings, &output);
        request.accel = Some(&device);
        request.options.strict_footage = true;
        let mut cx = Cx::new(&request);
        *cx.choice.lock().unwrap() = None;
        cx.clip_crop = false;
        cx.exact_holds = false;
        cx.sparse_tiles = false;
        let comp = cx.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let format = if depth == BitDepth::Bpc8 { SurfaceFormat::Nv12 { dither: false } } else { SurfaceFormat::P010Le };
        let input = Input::Surface { format, lease: true };
        let frames = block_on(cx.movie_frames(comp, vec![3], &Held::new(), (Channels::Rgb, w, h), input));
        assert_eq!(cx.choice().unwrap().renderer, crate::JobRenderer::Gpu);
        assert_eq!(device.calls.load(Relaxed), if field_render == FieldRender::Off { 1 } else { 2 });
        assert_eq!(device.ends.load(Relaxed), device.calls.load(Relaxed));
        assert_eq!(cx.gpu_fallback_frames.load(Relaxed), u64::from(lose_second));

        let reference = job(&project, id, &settings, &output);
        let mut full = Cx::new(&reference);
        full.clip_crop = false;
        let image = full.frame(full.comp().unwrap(), 3);
        let owned = if depth == BitDepth::Bpc8 { Input::ByteSurface(ByteSurface::Nv12) } else { input };
        let expected = owned.pack(&full, full.comp().unwrap(), &image, Channels::Rgb, w, h);
        match (frames[0].as_ref(), expected) {
            (Pixels::ByteSurface(a, bytes), Pixels::ByteSurface(b, want)) => assert_eq!((*a, bytes), (b, &want)),
            (Pixels::Surface(a, bytes), Pixels::Surface(b, want)) => assert_eq!((*a, bytes), (b, &want)),
            _ => panic!("unexpected surface at {depth:?}"),
        }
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
