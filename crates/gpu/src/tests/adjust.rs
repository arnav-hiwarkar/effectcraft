//! Adjustment layers on the GPU vs the CPU: GPU-only stacks (resident on the device), mixed
//! stacks (CPU effects in between read back and upload), masks, opacity, colour management.

use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, ColorSpace, MaskMode, MatteKind, TrackMatte};
use effectcraft_render::{Backend, FxStep, FxTarget, RenderOpts, Renderer};
use effectcraft_time::Tick;

use crate::tests::{Pattern, Scene, c, check, compare_at, gpu, n, opts, set};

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

#[test]
fn pass_batch_matches_separate_dispatches_across_a_hazard() {
    let Some(g) = gpu() else { return };
    let separate = crate::Gpu::from_context(g.ctx.without_kernel("grade_chain"));
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let mut s = Scene::new(depth);
        let mut layer = s.footage(77, 43);
        for i in 0..16 {
            if i == 14 {
                s.effect(&mut layer, "ec.color.brightnesscontrast", &[("brightness", n(11.0))]);
            }
            if i % 3 == 0 {
                s.effect(&mut layer, "ec.color.tint", &[("white", c(0.6, 0.8, 0.9)), ("amount", n(29.0))]);
            } else {
                s.effect(&mut layer, "ec.channel.invert", &[("channel", Value::Enum(i % 4)), ("blend", n(17.0))]);
            }
        }
        s.push(layer);
        let mut device = g.ctx.test_context();
        device.pass_batch = true;
        let batched = crate::Gpu::from_context(device);
        let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(&batched));
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let layer = ctx.comp.layers.iter().next().unwrap();
        let reference = r.with_accel(Some(&separate)).layer_input(&ctx, layer, usize::MAX).unwrap();
        let got = r.layer_input(&ctx, layer, usize::MAX).unwrap();
        assert_eq!(got.img, reference.img);
        let stats = batched.ctx.transfer_stats();
        assert_eq!(stats.batch_passes, 16);
        assert_eq!((stats.batch_capacity, stats.batch_hazards, stats.batch_ends), (1, 1, 1));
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

/// Exercise the actual export walk against the uncropped GPU walk. A missed
/// optimisation would leave the same pixels but still upload the white matte.
#[test]
fn sparse_adjustments_keep_fractional_edges_and_recheck_changed_effects() {
    let Some(g) = gpu() else { return };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
        let mut s = Scene::new(depth);
        let bg = s.footage(97, 61);
        s.push(bg);
        let mut grade = s.solid([0.0; 3], 19, 13);
        grade.switches.adjustment = true;
        s.effect(&mut grade, "ec.channel.invert", &[]);
        let render = |scene: &Scene, export| {
            let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.gpu_export = export;
            r.accel = Some(g);
            let before = g.context().transfer_stats().upload_bytes;
            let result = g.render(&r, scene.cid, Tick::ZERO).unwrap();
            (result.data, g.context().transfer_stats().upload_bytes - before)
        };
        s.push(grade.clone());
        for (x, y, opacity) in [(48.5, 30.5, 100.0), (42.125, 19.75, 62.5), (4.25, 2.375, 33.0), (95.125, 57.625, 80.0)] {
            set(&mut grade, "transform/position", crate::tests::v3(x, y));
            set(&mut grade, "transform/opacity", n(opacity));
            s.p.comp_mut(s.cid).unwrap().layers[0] = grade.clone();
            let (expected, full) = render(&s, false);
            let (actual, patch) = render(&s, true);
            assert_eq!(actual, expected, "{depth:?} at {x},{y}");
            assert!(patch < full, "the virtual footprint still uploaded");
        }
        // Sampled taps need only a halo. The larger running Gaussian at
        // the far corner would need both prefixes, so it must stay whole.
        let mut sampled = grade.clone();
        s.effect(&mut sampled, "ec.blur.gaussian", &[("blurriness", n(3.5))]);
        s.p.comp_mut(s.cid).unwrap().layers[0] = sampled;
        let (expected, full) = render(&s, false);
        let (actual, patch) = render(&s, true);
        assert_eq!(actual, expected);
        assert!(patch < full);
        s.effect(&mut grade, "ec.blur.gaussian", &[("blurriness", n(6.0))]);
        s.p.comp_mut(s.cid).unwrap().layers[0] = grade.clone();
        assert_eq!(render(&s, true), render(&s, false));
        // Near the origin both running sums start on the original grid.
        set(&mut grade, "transform/position", crate::tests::v3(7.125, 5.75));
        s.effect(&mut grade, "ec.blur.fastbox", &[("radius", n(1.0)), ("iterations", n(2.0))]);
        s.p.comp_mut(s.cid).unwrap().layers[0] = grade;
        let (expected, full) = render(&s, false);
        let (actual, patch) = render(&s, true);
        assert_eq!(actual, expected);
        assert!(patch < full);
    }
}

/// The planner can be checked without an adapter. Orthogonal sampled
/// blurs expand only the axes they read. A long running sum needs its
/// prefix even when the same radius alone would still fit.
#[test]
fn adjustment_support_composes_per_axis_and_declines_large_prefixes() {
    let mut scene = Scene::new(BitDepth::Bpc8);
    let mut base = scene.solid([0.2; 3], 17, 11);
    base.switches.adjustment = true;
    set(&mut base, "transform/position", crate::tests::v3(65.25, 42.25));
    let mut horizontal = base.clone();
    scene.effect(&mut horizontal, "ec.blur.gaussian", &[("blurriness", n(2.0)), ("dimensions", Value::Enum(1))]);
    let mut both = horizontal.clone();
    scene.effect(&mut both, "ec.blur.gaussian", &[("blurriness", n(2.0)), ("dimensions", Value::Enum(2))]);
    let mut running = base.clone();
    scene.effect(&mut running, "ec.blur.fastbox", &[("radius", n(2.0)), ("iterations", n(1.0))]);
    let mut spatial = base.clone();
    scene.effect(&mut spatial, "ec.stylize.mosaic", &[]);
    scene.push(base.clone());
    let r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
    let size =
        |l: &effectcraft_project::Layer| crate::ops::AdjustmentPatch::new(&r, &ctx, l, (scene.comp.width, scene.comp.height), 1.0).map(|patch| patch.size);
    let (w, h) = size(&base).unwrap();
    let (x, y) = size(&horizontal).unwrap();
    assert!(x > w && y == h);
    let (xy_w, xy_h) = size(&both).unwrap();
    assert!(xy_w == x && xy_h > y);
    assert!(size(&running).is_none());
    assert!(size(&spatial).is_none());
}

/// A late decline must preserve both the accepted prefix and the ordinary CPU
/// crossing. The final frame download must never count against the effect stack.
#[test]
fn placement_preserves_pixels_and_traffic_with_and_without_a_decline() {
    let Some(g) = gpu() else { return };
    for decline in [false, true] {
        let mut effects = vec![("ec.channel.invert", vec![])];
        if decline {
            effects.push(("ec.color.cckernel", vec![("blendWithOriginal", n(40.0))]));
        }
        let s = adjustment_scene(BitDepth::Bpc32, &effects, false);
        let render = |flag| {
            // Separate counters and upload caches on the same device.
            let mut ctx = g.ctx.without_kernel("grade_chain");
            ctx.placement = crate::placement::Placement::from_flags(flag, None);
            let device = crate::Gpu::from_context(ctx);
            let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(&device));
            let image = device.render(&r, s.cid, Tick::ZERO).unwrap();
            (image, device.ctx.transfer_stats(), device.ctx.placement_stats())
        };
        let (reference, traffic, off) = render(None);
        let (observed, measured, on) = render(Some(std::ffi::OsStr::new("1")));
        assert!(off.is_none());
        assert_eq!(observed, reference);
        assert_eq!(measured, traffic);
        let stats = on.unwrap();
        let invert = g.ctx.has_kernel("pointwise");
        let host_steps = u64::from(!invert) + u64::from(decline);
        assert_eq!((stats.declined_stacks, stats.empty_stacks), (0, 0));
        assert_eq!(stats.gpu_steps, u64::from(invert));
        assert_eq!(stats.resident_stacks, u64::from(host_steps == 0));
        assert_eq!(stats.readback_stacks, u64::from(host_steps != 0));
        assert_eq!(stats.short_runs, host_steps);
        assert_eq!(stats.cpu_callbacks, host_steps);
        assert_eq!(stats.stack_readback_bytes, traffic.float_payload - traffic.frame_payload);
    }
}
