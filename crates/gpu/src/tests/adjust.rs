//! Adjustment layers on the GPU vs the CPU: GPU-only stacks (resident on the device), mixed
//! stacks (CPU effects in between read back and upload), masks, opacity, colour management.

use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, ColorSpace, MaskMode, MatteKind, TrackMatte};
use effectcraft_render::{Backend, FxStep, FxTarget, RenderOpts, Renderer};
use effectcraft_time::Tick;

use crate::tests::{Pattern, Scene, c, check, compare_at, gpu, n, opts, set, v3};

fn edge_adjustment(depth: BitDepth, stack: &[(&str, Vec<(&str, Value)>)]) -> Scene {
    let mut s = Scene::new(depth);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut m = s.solid([0.1, 0.8, 0.3], 7, 6);
    m.switches.video = false;
    set(&mut m, "transform/position", v3(86.25, 54.75));
    let mut adj = s.solid([1.0; 3], 19, 15);
    adj.switches.adjustment = true;
    adj.track_matte = Some(TrackMatte { layer: s.push(m), kind: MatteKind::LumaInverted });
    set(&mut adj, "transform/position", v3(93.5, 57.5));
    set(&mut adj, "transform/opacity", n(67.0));
    let mask = build::mask(&mut Ids(&mut s.p.next_id), "Mask", ShapePath::ellipse([9.5, 7.5], 18.0, 14.0), MaskMode::Add, [255, 255, 0]);
    adj.props.sub_mut("masks").unwrap().children.push(mask.into());
    for (name, values) in stack {
        s.effect(&mut adj, name, values);
    }
    s.push(adj);
    s
}

#[test]
fn adjustment_halos_add_at_the_clipped_edge_and_decline_spatial_remapping() {
    let plan = |scene: &Scene| {
        let r = Renderer::new(&scene.p, &Pattern, opts());
        let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
        let layer = ctx.comp.layers.iter().find(|l| l.switches.adjustment).unwrap();
        r.adjustment_window(&ctx, layer, (97, 61))
    };
    let blur = ("ec.blur.gaussian", vec![("blurriness", n(2.0))]);
    let once = plan(&edge_adjustment(BitDepth::Bpc32, std::slice::from_ref(&blur))).unwrap();
    let twice = plan(&edge_adjustment(BitDepth::Bpc32, &[blur.clone(), blur])).unwrap();
    let c = once.covered;
    assert_eq!(twice.covered, c);
    assert!(!once.alpha.is_empty());
    assert_eq!(once.alpha.len(), ((c.x1 - c.x0) * (c.y1 - c.y0)) as usize);
    assert!(once.input.x0 < c.x0 && twice.input.x0 < once.input.x0);
    assert_eq!(c.x0 - twice.input.x0, 2 * (c.x0 - once.input.x0));
    assert_eq!((twice.input.x1, twice.input.y1), (97, 61));
    let lateral = [("ec.blur.gaussian", vec![("blurriness", n(2.0)), ("dimensions", Value::Enum(1))])];
    let horizontal = plan(&edge_adjustment(BitDepth::Bpc32, &lateral)).unwrap();
    assert_eq!((horizontal.input.x0, horizontal.input.x1), (once.input.x0, once.input.x1));
    assert_eq!((horizontal.input.y0, horizontal.input.y1), (c.y0, c.y1));
    let unsupported = edge_adjustment(BitDepth::Bpc32, &[("ec.distort.rollingshutterrepair", vec![])]);
    assert!(plan(&unsupported).is_none());
    // Only the CPU stack carries a canvas origin for its noise generator.
    let noise = edge_adjustment(BitDepth::Bpc32, &[("ec.noise.noise", vec![("amount", n(30.0))])]);
    assert!(plan(&noise).is_none());
    let mut screen = edge_adjustment(BitDepth::Bpc32, &[]);
    let adj = screen.p.comp_mut(screen.cid).unwrap().layers.find_mut(|l| l.switches.adjustment).unwrap();
    adj.blend_mode = effectcraft_color::BlendMode::Screen;
    assert!(plan(&screen).is_none());
    let mut dense = edge_adjustment(BitDepth::Bpc32, &[]);
    let mut provider = dense.solid([1.0; 3], 97, 61);
    provider.switches.video = false;
    let id = dense.push(provider);
    let adj = dense.p.comp_mut(dense.cid).unwrap().layers.find_mut(|l| l.switches.adjustment).unwrap();
    adj.track_matte = Some(TrackMatte { layer: id, kind: MatteKind::Alpha });
    assert!(plan(&dense).is_none());
}

#[test]
fn local_adjustment_effects_and_inverted_matte_match_cpu_at_odd_edges() {
    if gpu().is_none() {
        return;
    }
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for scale in [1.0, 0.5] {
            let stack = [
                ("ec.blur.gaussian", vec![("blurriness", n(2.0))]),
                ("ec.blur.fastbox", vec![("radius", n(2.0)), ("iterations", n(2.0))]),
                ("ec.color.levels", vec![("gamma", n(1.4))]),
            ];
            let mut s = edge_adjustment(depth, &stack);
            let comp = s.p.comp_mut(s.cid).unwrap();
            comp.enable_motion_blur = true;
            let adj = comp.layers.find_mut(|l| l.switches.adjustment).unwrap();
            adj.switches.motion_blur = true;
            adj.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(74.0, 50.0)), Keyframe::new(Tick::from_seconds_f64(0.25), v3(96.0, 59.0))];
            let before = crate::ops::ADJUSTED_PIXELS.with(std::cell::Cell::get);
            let mixed_before = crate::ops::MIX_PIXELS.with(std::cell::Cell::get);
            let result = compare_at(&s, RenderOpts { scale, ..opts() }, Tick::from_seconds_f64(0.2));
            let pixels = crate::ops::ADJUSTED_PIXELS.with(std::cell::Cell::get) - before;
            let mixed = crate::ops::MIX_PIXELS.with(std::cell::Cell::get) - mixed_before;
            let (w, h) = effectcraft_render::frame_size(97, 61, scale);
            assert!(pixels > 0 && pixels < u64::from(w) * u64::from(h));
            assert!(mixed > 0 && mixed < pixels, "the blur halo must stay outside the patch");
            check(&format!("local adjustment {depth:?} at {scale}"), result, 0.0);
        }
    }
}

#[test]
fn one_pixel_adjustment_keeps_the_rest_of_the_canvas_and_rounds_the_mix() {
    let mut s = Scene::new(BitDepth::Bpc8);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut adj = s.solid([1.0; 3], 1, 1);
    adj.switches.adjustment = true;
    set(&mut adj, "transform/position", v3(96.5, 60.5));
    set(&mut adj, "transform/opacity", n(42.0));
    s.effect(&mut adj, "ec.channel.invert", &[]);
    s.push(adj);
    check("single adjusted pixel", compare_at(&s, opts(), Tick::ZERO), 0.0);
}

#[test]
fn overlapping_adjustment_patches_match_full_mixes_without_changing_shared_inputs() {
    use crate::context::Enc;
    use crate::ops;
    use effectcraft_raster::Image;
    use effectcraft_render::{AdjustmentRegion, color::PxRect};

    let Some(g) = gpu() else { return };
    let ctx = g.context();
    let mut e = Enc::new(ctx);
    let source = ctx.upload_image(&Image::filled(79, 53, [0.11, 0.4, 0.21, 0.63])).unwrap();
    let bits = |img: Image| img.data.into_iter().map(|px| px.map(f32::to_bits)).collect::<Vec<_>>();
    let pixels = || ops::MIX_PIXELS.with(std::cell::Cell::get);
    for levels in [None, Some(255.0), Some(32768.0)] {
        let mut canvas = || {
            let base = e.image(79, 53);
            e.copy_into(&source, &base, 0, 0);
            if let Some(l) = levels { ops::quantize(&mut e, &base, l) } else { base }
        };
        let mut local = canvas();
        let mut full = canvas();
        for (x, y) in [(61, 41), (64, 43), (70, 46), (3, 5), (63, 44)] {
            let covered = PxRect { x0: x, y0: y, x1: x + 9, y1: y + 7 };
            let input = PxRect { x0: x - 2, y0: y - 3, x1: (x + 11).min(79), y1: (y + 10).min(53) };
            let mut img = Image::new(input.x1 - input.x0, input.y1 - input.y0);
            for (i, p) in img.data.iter_mut().enumerate() {
                *p = [(i % 11) as f32 / 15.0, (i % 17) as f32 / 24.0, 0.1, 0.75];
            }
            let adjusted = ctx.upload_image(&img).unwrap();
            let window = AdjustmentRegion { covered, input, alpha: (0..63).map(|i| (i % 7) as f32 / 6.0).collect() };
            let saved = full.clone();
            let prior = bits(e.download(&saved).unwrap());
            let before = pixels();
            ops::adjust_window(&mut e, &mut local, &adjusted, &window, 0.73, levels);
            let middle = pixels();
            ops::adjust_window(&mut e, &mut full, &adjusted, &window, 0.73, levels);
            assert!(10 * (middle - before) < pixels() - middle);
            assert_eq!(prior, bits(e.download(&saved).unwrap()));
            assert_eq!(bits(e.download(&local).unwrap()), bits(e.download(&full).unwrap()), "at {x},{y}, levels {levels:?}");
        }
    }
}

#[test]
fn an_open_foreign_read_prevents_adjustment_writes_after_the_clone_drops() {
    use crate::context::Enc;

    let Some(g) = gpu() else { return };
    let ctx = g.context();
    let mut owner = Enc::new(ctx);
    let mut reader = Enc::new(ctx);
    let mut canvas = owner.image(7, 5);
    assert!(owner.private_canvas(&mut canvas));
    assert!(!reader.private_canvas(&mut canvas));
    let alias = canvas.clone();
    assert!(!owner.private_canvas(&mut canvas));
    let read = reader.image(7, 5);
    reader.copy_into(&alias, &read, 0, 0);
    drop(alias);
    assert!(!owner.private_canvas(&mut canvas));
    let mut shared_zero = owner.zeros(7, 5);
    assert!(!owner.private_canvas(&mut shared_zero));
    let mut lent = Enc::lent(ctx);
    let mut transient = lent.image(7, 5);
    assert!(!lent.private_canvas(&mut transient));
}

#[test]
fn a_private_unrounded_exterior_requires_a_full_adjustment_store() {
    use crate::ops;
    use effectcraft_raster::Image;
    use effectcraft_render::{AdjustmentRegion, color::PxRect};

    let Some(g) = gpu() else { return };
    let ctx = g.context();
    let mut e = crate::context::Enc::new(ctx);
    let mut canvas = e.image(19, 11);
    let source = ctx.upload_image(&Image::filled(19, 11, [0.23, 0.04, 0.35, 0.49])).unwrap();
    e.copy_into(&source, &canvas, 0, 0);
    let corner = PxRect { x0: 18, y0: 10, x1: 19, y1: 11 };
    let window = AdjustmentRegion { covered: corner, input: corner, alpha: vec![1.0] };
    let adjusted = e.zeros(1, 1);
    let reference = ops::quantize(&mut e, &source, 255.0);
    ops::adjust_window(&mut e, &mut canvas, &adjusted, &window, 1.0, Some(255.0));
    let mut expected = e.download(&reference).unwrap();
    *expected.data.last_mut().unwrap() = [0.0; 4];
    assert_eq!(e.download(&canvas).unwrap(), expected);
}

fn adjustment_scene(depth: BitDepth, stack: &[(&str, Vec<(&str, Value)>)], masked: bool) -> Scene {
    let mut s = Scene::new(depth);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut l = s.footage(60, 40);
    set(&mut l, "transform/rotation", Value::Scalar(15.0));
    s.push(l);
    let mut adj = s.solid([1.0, 1.0, 1.0], 80, 50);
    adj.switches.adjustment = true;
    set(&mut adj, "transform/opacity", Value::Scalar(75.0));
    set(&mut adj, "transform/rotation", Value::Scalar(-6.0));
    for (id, vals) in stack {
        s.effect(&mut adj, id, vals);
    }
    if masked {
        let mut next = s.p.next_id;
        let m = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::ellipse([40.0, 25.0], 60.0, 40.0), MaskMode::Add, [255, 255, 0]);
        s.p.next_id = next;
        adj.props.sub_mut("masks").unwrap().children.push(m.into());
    }
    s.push(adj);
    let top = s.solid([0.2, 0.6, 0.9], 20, 20);
    s.push(top);
    s
}

fn gpu_stack() -> Vec<(&'static str, Vec<(&'static str, Value)>)> {
    vec![
        ("ec.blur.gaussian", vec![("blurriness", n(6.0))]),
        ("ec.color.levels", vec![("inBlack", n(0.1)), ("gamma", n(1.4))]),
        ("ec.color.tint", vec![("black", c(0.1, 0.0, 0.2)), ("amount", n(60.0))]),
    ]
}

#[test]
fn gpu_adjustment_chains_match_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for masked in [false, true] {
            let s = adjustment_scene(depth, &gpu_stack(), masked);
            check(&format!("gpu adjustment {depth:?} masked {masked}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
            check(&format!("gpu adjustment {depth:?} masked {masked} half"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
        }
    }
}

#[test]
fn mixed_adjustment_chains_fall_back_per_effect() {
    let mut stack = gpu_stack();
    stack.insert(1, ("ec.distort.rollingshutterrepair", vec![]));
    stack.push(("ec.stylize.glow", vec![("threshold", n(30.0))]));
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let s = adjustment_scene(depth, &stack, true);
        check(&format!("mixed adjustment {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
    // Colour-managed: effects run in the working space, compositing in linear light.
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let mut s = adjustment_scene(depth, &stack, false);
        s.p.settings.working_space = Some(ColorSpace::Rec709);
        s.p.settings.blend_linear = true;
        check(&format!("colour-managed adjustment {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

/// A track matte limits where the adjustment shows, as on the CPU (#1201).
#[test]
fn track_mattes_limit_gpu_adjustments_like_the_cpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for kind in [MatteKind::Alpha, MatteKind::AlphaInverted, MatteKind::Luma, MatteKind::LumaInverted] {
            let mut s = adjustment_scene(depth, &gpu_stack(), false);
            let mut matte = s.footage(50, 30);
            matte.switches.video = false;
            set(&mut matte, "transform/rotation", Value::Scalar(10.0));
            let mid = s.push(matte);
            let c = s.p.comp_mut(s.cid).unwrap();
            let adj = c.layers.find_mut(|l| l.switches.adjustment).unwrap();
            adj.track_matte = Some(TrackMatte { layer: mid, kind });
            check(&format!("matted adjustment {kind:?} {depth:?}"), compare_at(&s, opts(), Tick::ZERO), 0.0);
        }
    }
}

/// Counts where each run of the stack goes.
#[derive(Default)]
struct Probe {
    gpu: usize,
    cpu: usize,
}

impl FxTarget for Probe {
    fn gpu(&mut self, steps: &[FxStep]) -> bool {
        self.gpu += steps.len();
        true
    }
    fn cpu(&mut self, _f: &mut dyn FnMut(effectcraft_effects::Buf) -> effectcraft_effects::Buf) {
        self.cpu += 1;
    }
}

#[test]
fn adjustment_stacks_split_into_gpu_runs_and_cpu_steps() {
    let Some(g) = gpu() else { return };
    let mut stack = gpu_stack();
    stack.insert(1, ("ec.generate.fractal", vec![]));
    let s = adjustment_scene(BitDepth::Bpc32, &stack, false);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
    let adj = ctx.comp.layers.iter().find(|l| l.switches.adjustment).unwrap();
    let mut p = Probe::default();
    r.run_effects_on(&ctx, adj, true, &mut p);
    assert_eq!((p.gpu, p.cpu), (3, 1));
}

#[test]
fn composite_reads_the_original_adjustment_input_on_gpu() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        for mode in [0, 1, 2, 4, 15] {
            for rgb in [false, true] {
                let stack = vec![
                    ("ec.channel.invert", vec![]),
                    ("ec.channel.cccomposite", vec![("compositeOriginal", Value::Enum(mode)), ("opacity", n(65.0)), ("rgbOnly", Value::Bool(rgb))]),
                ];
                let s = adjustment_scene(depth, &stack, true);
                check(&format!("original adjustment {depth:?} mode {mode} rgb {rgb}"), compare_at(&s, RenderOpts { scale: 0.5, ..opts() }, Tick::ZERO), 0.0);
            }
        }
    }
}

/// An odd alpha image and enough operations to cross the uniform block
/// boundary. Removing just the fused kernel exercises the original fallback.
#[test]
fn resident_grades_match_single_passes_and_cpu() {
    use crate::tests::{diff, tolerance};
    let Some(g) = gpu() else { return };
    let separate = crate::Gpu::from_context(g.ctx.without_kernel("grade_chain"));
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut layer = s.footage(77, 43);
        s.effect(&mut layer, "ec.generate.fill", &[("color", c(0.25, 0.75, 0.4)), ("opacity", n(61.0)), ("invert", Value::Bool(true))]);
        s.effect(&mut layer, "ec.channel.invert", &[("channel", Value::Enum(1))]);
        s.effect(&mut layer, "ec.color.tint", &[("black", c(0.3, 0.2, 0.1)), ("amount", n(41.0))]);
        s.effect(&mut layer, "ec.channel.invert", &[("channel", Value::Enum(effectcraft_effects::INVERT_ALPHA)), ("blend", n(37.0))]);
        s.effect(&mut layer, "ec.channel.invert", &[("channel", Value::Enum(2))]);
        s.effect(&mut layer, "ec.color.tint", &[("white", c(0.6, 0.8, 0.9)), ("amount", n(29.0))]);
        s.effect(&mut layer, "ec.channel.invert", &[("blend", n(24.0))]);
        s.push(layer);
        let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let layer = ctx.comp.layers.iter().next().unwrap();
        let cpu = r.with_accel(None).layer_input(&ctx, layer, usize::MAX).unwrap();
        let singles = r.with_accel(Some(&separate)).layer_input(&ctx, layer, usize::MAX).unwrap();
        let input = r.layer_input(&ctx, layer, 0).unwrap();
        let src = g.ctx.upload_image(&input.img).unwrap();
        let mut e = crate::context::Enc::new(&g.ctx);
        let mut fx = crate::effects::GpuFx::new(&mut e, src, input.offset, input.scale, r.pipe().levels);
        let before = g.ctx.transfer_stats();
        r.run_layer_effects_on(&ctx, layer, &mut fx);
        let (out, offset, scale) = fx.finish().unwrap();
        let after = g.ctx.transfer_stats();
        if g.ctx.has_kernel("grade_chain") {
            assert_eq!((after.uploads, after.readbacks), (before.uploads, before.readbacks));
            // Scratch poisoning in tests also records one fill per dispatch.
            assert!(e.pending_dispatches() < 7);
        }
        let got = e.download(&out).unwrap();
        for want in [cpu, singles] {
            assert_eq!((offset, scale), (want.offset, want.scale));
            let mut d = diff(&want.img, &got, tolerance(depth));
            d.quantized = depth != BitDepth::Bpc32;
            check(&format!("resident grades {depth:?}"), Some(d), 0.0);
        }
    }
}

/// The convolution kernel advertises GPU support but declines Blend with Original at
/// dispatch. Its successful prefix must survive, including the expanded grid. One
/// CPU island should cost one round trip regardless of prefix length.
#[test]
fn late_kernel_decline_keeps_the_completed_prefix() {
    use crate::tests::{diff, tolerance};
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for count in [1, 19] {
            let mut s = Scene::new(depth);
            let mut layer = s.footage(77, 43);
            s.effect(&mut layer, "ec.utility.growbounds", &[("pixels", n(3.0))]);
            for _ in 0..count {
                s.effect(&mut layer, "ec.channel.invert", &[]);
            }
            s.effect(&mut layer, "ec.color.cckernel", &[("offset", n(0.2)), ("blendWithOriginal", n(40.0))]);
            s.effect(&mut layer, "ec.color.tint", &[("amount", n(45.0))]);
            s.push(layer);
            let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
            let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
            let layer = ctx.comp.layers.iter().next().unwrap();
            let cpu = r.with_accel(None).layer_input(&ctx, layer, usize::MAX).unwrap();
            let label = format!("late decline {depth:?}, {count} inversions");
            let parity = |image: &effectcraft_raster::Image, offset, scale| {
                assert_eq!((image.width, image.height), (cpu.img.width, cpu.img.height));
                assert_eq!((offset, scale), (cpu.offset, cpu.scale));
                let mut d = diff(&cpu.img, image, tolerance(depth));
                d.quantized = depth != BitDepth::Bpc32;
                check(&label, Some(d), 0.0);
            };
            let before = g.ctx.transfer_stats();
            let host = r.layer_input(&ctx, layer, usize::MAX).unwrap();
            let after = g.ctx.transfer_stats();
            parity(&host.img, host.offset, host.scale);
            if g.ctx.has_kernel("pointwise") {
                // Two GPU runs, one on each side of the CPU barrier.
                assert_eq!((after.uploads - before.uploads, after.readbacks - before.readbacks), (2, 2), "{label}");
            }

            let input = r.layer_input(&ctx, layer, 0).unwrap();
            let src = g.ctx.upload_image(&input.img).unwrap();
            let mut e = crate::context::Enc::new(&g.ctx);
            let mut fx = crate::effects::GpuFx::new(&mut e, src, input.offset, input.scale, r.pipe().levels);
            let before = g.ctx.transfer_stats();
            r.run_layer_effects_on(&ctx, layer, &mut fx);
            let (out, offset, scale) = fx.finish().unwrap();
            let after = g.ctx.transfer_stats();
            if g.ctx.has_kernel("pointwise") {
                assert_eq!((after.uploads - before.uploads, after.readbacks - before.readbacks), (1, 1), "{label}");
                // The one CPU read is of the expanded prefix, never of the initial image.
                assert_eq!(after.readback_bytes - before.readback_bytes, std::mem::size_of_val(cpu.img.data.as_slice()) as u64);
            }
            parity(&e.download(&out).unwrap(), offset, scale);
        }
    }
}

/// The matte is CPU-only. The HDR setting on Lumetri declines within a
/// GPU-capable run. Neither boundary should send an intervening grade
/// across the bus, including when the stack starts with a CPU buffer.
#[test]
fn short_grades_between_cpu_effects_share_one_round_trip() {
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut layer = s.footage(77, 43);
        s.effect(&mut layer, "ec.obsolete.mochashape", &[]);
        s.effect(&mut layer, "ec.control.slider", &[]);
        s.effect(&mut layer, "ec.color.lumetri", &[("highDynamicRange", Value::Bool(true))]);
        s.effect(&mut layer, "ec.channel.invert", &[("blend", n(31.0))]);
        s.effect(&mut layer, "ec.control.point", &[]);
        s.effect(&mut layer, "ec.color.tint", &[("amount", n(48.0))]);
        s.effect(&mut layer, "ec.color.lumetri", &[("highDynamicRange", Value::Bool(true))]);
        s.effect(&mut layer, "ec.color.cckernel", &[("offset", n(0.15)), ("blendWithOriginal", n(35.0))]);
        s.effect(&mut layer, "ec.channel.invert", &[]);
        s.effect(&mut layer, "ec.obsolete.mochashape", &[]);
        s.push(layer);
        let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let layer = ctx.comp.layers.iter().next().unwrap();
        let cpu = r.with_accel(None).layer_input(&ctx, layer, usize::MAX).unwrap();
        let before = g.ctx.transfer_stats();
        let host = r.layer_input(&ctx, layer, usize::MAX).unwrap();
        let after = g.ctx.transfer_stats();
        assert_eq!((after.uploads, after.readbacks), (before.uploads, before.readbacks));
        assert_eq!(host.img, cpu.img);

        let input = r.layer_input(&ctx, layer, 0).unwrap();
        let src = g.ctx.upload_image(&input.img).unwrap();
        let mut e = crate::context::Enc::new(&g.ctx);
        let mut fx = crate::effects::GpuFx::new(&mut e, src, input.offset, input.scale, r.pipe().levels);
        let before = g.ctx.transfer_stats();
        r.run_layer_effects_on(&ctx, layer, &mut fx);
        let (out, offset, scale) = fx.finish().unwrap();
        let after = g.ctx.transfer_stats();
        assert_eq!((after.uploads - before.uploads, after.readbacks - before.readbacks), (1, 1));
        assert_eq!((offset, scale), (cpu.offset, cpu.scale));
        assert_eq!(e.download(&out).unwrap(), cpu.img);
    }
}

#[test]
fn a_masked_fill_ends_a_resident_grade_run() {
    let stack = [
        ("ec.channel.invert", vec![]),
        ("ec.color.tint", vec![("amount", n(40.0))]),
        ("ec.generate.fill", vec![("allMasks", Value::Bool(true)), ("invert", Value::Bool(true))]),
        ("ec.channel.invert", vec![("blend", n(17.0))]),
        ("ec.color.cccolorneutralizer", vec![("view", Value::Enum(1)), ("midtonesBalance", c(0.3, 0.7, 0.5))]),
    ];
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let s = adjustment_scene(depth, &stack, true);
        check("masked fill between grades", compare_at(&s, opts(), Tick::ZERO), 0.0);
    }
}

/// A second composite still needs the input from before inversion and padding.
/// A missing explicit Top Layer forces the CPU route, which must see that same image.
#[test]
fn original_survives_padding_reuse_and_cpu_fallback() {
    use crate::tests::{diff, tolerance};
    let Some(g) = gpu() else { return };
    for fallback in [false, true] {
        for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
            let mut s = Scene::new(depth);
            let mut layer = s.footage(77, 43);
            s.effect(&mut layer, "ec.channel.invert", &[]);
            s.effect(&mut layer, "ec.channel.cccomposite", &[("opacity", n(35.0))]);
            s.effect(&mut layer, "ec.utility.growbounds", &[("pixels", n(4.0))]);
            let top = Value::Layer(fallback.then_some(u64::MAX));
            s.effect(&mut layer, "ec.channel.cccomposite", &[("topLayer", top), ("opacity", n(60.0))]);
            // If a GPU run resumes here, its input differs from the stack original.
            s.effect(&mut layer, "ec.channel.cccomposite", &[("opacity", n(50.0))]);
            s.push(layer);
            let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
            let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
            let layer = ctx.comp.layers.iter().next().unwrap();
            let cpu = r.with_accel(None).layer_input(&ctx, layer, usize::MAX).unwrap();
            let kernels = g.ctx.has_kernel("pointwise") && g.ctx.has_kernel("fp2_point");
            let before = g.ctx.transfer_stats();
            let host = r.layer_input(&ctx, layer, usize::MAX).unwrap();
            let after = g.ctx.transfer_stats();
            if kernels && !fallback {
                assert_eq!((after.uploads - before.uploads, after.readbacks - before.readbacks), (1, 1));
            }
            assert_eq!((host.img.width, host.img.height, host.offset, host.scale), (cpu.img.width, cpu.img.height, cpu.offset, cpu.scale));
            let mut d = diff(&cpu.img, &host.img, tolerance(depth));
            d.quantized = depth != BitDepth::Bpc32;
            check(&format!("host original {depth:?} fallback={fallback}"), Some(d), 0.0);

            let input = r.layer_input(&ctx, layer, 0).unwrap();
            let src = g.ctx.upload_image(&input.img).unwrap();
            let mut e = crate::context::Enc::new(&g.ctx);
            let mut fx = crate::effects::GpuFx::new(&mut e, src, input.offset, input.scale, r.pipe().levels);
            if kernels && !fallback {
                fx.require_resident();
            }
            let before = g.ctx.transfer_stats();
            r.run_layer_effects_on(&ctx, layer, &mut fx);
            let (out, offset, scale) = fx.finish().unwrap();
            let after = g.ctx.transfer_stats();
            if kernels {
                // The fallback reads the original and current images and uploads the result.
                let expected = if fallback { (2, 1) } else { (0, 0) };
                assert_eq!((after.readbacks - before.readbacks, after.uploads - before.uploads), expected);
            }
            assert_eq!((out.width, out.height, offset, scale), (cpu.img.width, cpu.img.height, cpu.offset, cpu.scale));
            let mut d = diff(&cpu.img, &e.download(&out).unwrap(), tolerance(depth));
            d.quantized = depth != BitDepth::Bpc32;
            check(&format!("original after padding {depth:?} fallback={fallback}"), Some(d), 0.0);
        }
    }
}
