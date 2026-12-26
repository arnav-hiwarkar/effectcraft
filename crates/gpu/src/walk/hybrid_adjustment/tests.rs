use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{BitDepth, ColorSpace, MatteKind, TrackMatte};
use effectcraft_render::{Backend, RenderOpts};
use effectcraft_time::Tick;

use super::*;
use crate::tests::{Pattern, Scene, check, diff, gpu, n, opts, pattern, set, tolerance, v3};

fn scene(depth: BitDepth, mode: BlendMode, kind: MatteKind) -> Scene {
    let mut scene = Scene::new(depth);
    scene.p.settings.working_space = Some(ColorSpace::Rec709);
    scene.p.settings.blend_linear = true;
    scene.p.comp_mut(scene.cid).unwrap().enable_motion_blur = true;
    let mut m = scene.solid([0.9, 0.4, 0.1], 12, 13);
    m.switches.video = false;
    set(&mut m, "transform/position", v3(45.25, 30.5));
    set(&mut m, "transform/opacity", n(70.0));
    let matte = scene.push(m);
    let mut layer = scene.solid([1.0; 3], 19, 15);
    layer.switches.adjustment = true;
    layer.switches.motion_blur = true;
    layer.track_matte = Some(TrackMatte { layer: matte, kind });
    layer.blend_mode = mode;
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, v3(21.5, 29.5)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(75.5, 32.5))];
    set(&mut layer, "transform/rotation", n(8.0));
    set(&mut layer, "transform/opacity", n(65.0));
    scene.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
    scene.effect(&mut layer, "ec.channel.invert", &[]);
    scene.effect(&mut layer, "ec.blur.fastbox", &[("radius", n(2.0)), ("iterations", n(2.0))]);
    scene.push(layer);
    scene
}

fn window(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<(Image, PxRect, PxRect)> {
    r.adjustment_window(ctx, layer, (ctx.comp.width, ctx.comp.height), false).ok()
}

#[test]
fn chained_halos_include_both_blurs_at_an_odd_canvas_edge() {
    let mut scene = Scene::new(BitDepth::Bpc32);
    let mut layer = scene.solid([1.0; 3], 13, 11);
    layer.switches.adjustment = true;
    set(&mut layer, "transform/position", v3(95.5, 1.5));
    scene.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(4.0))]);
    scene.effect(&mut layer, "ec.blur.fastbox", &[("radius", n(2.0)), ("iterations", n(2.0))]);
    scene.push(layer);
    let r = Renderer::new(&scene.p, &Pattern, opts());
    let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
    let (mask, cover, input) = window(&r, &ctx, &ctx.comp.layers[0]).unwrap();
    assert!(!mask.is_empty());
    assert_eq!((input.x1, input.y0), (ctx.comp.width, 0));
    assert_eq!((cover.x0 - input.x0, input.y1 - cover.y1), (10, 10));
}

#[test]
fn unsupported_spatial_pass_or_destination_dependent_mode_keeps_the_full_canvas() {
    for (effect, values, mode) in [
        ("ec.stylize.glow", vec![], BlendMode::Normal),
        ("ec.blur.fastbox", vec![("radius", n(1.5))], BlendMode::Screen),
        ("ec.blur.gaussian", vec![("dimensions", Value::Enum(1))], BlendMode::Normal),
        ("ec.channel.invert", vec![], BlendMode::StencilAlpha),
        ("ec.channel.invert", vec![], BlendMode::Dissolve),
    ] {
        let mut scene = Scene::new(BitDepth::Bpc32);
        let mut layer = scene.solid([1.0; 3], 8, 9);
        layer.switches.adjustment = true;
        layer.blend_mode = mode;
        scene.effect(&mut layer, effect, &values);
        scene.push(layer);
        let r = Renderer::new(&scene.p, &Pattern, opts());
        let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
        assert!(window(&r, &ctx, &ctx.comp.layers[0]).is_none(), "{effect} {mode:?}");
    }
}

#[test]
fn device_adjustment_matches_cpu_shutter_and_matte_and_keeps_the_shared_backdrop() {
    let Some(g) = gpu() else { return };
    let t = Tick::from_seconds_f64(0.25);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for (kind, mode) in [
            (MatteKind::Alpha, BlendMode::Normal),
            (MatteKind::Luma, BlendMode::Screen),
            (MatteKind::AlphaInverted, BlendMode::Screen),
            (MatteKind::LumaInverted, BlendMode::Normal),
        ] {
            let scene = scene(depth, mode, kind);
            let cpu = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() });
            let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let ctx = r.eval_ctx(scene.cid, t).unwrap();
            let layer = &ctx.comp.layers[0];
            let win = window(&r, &ctx, layer).expect("small moving adjustment admitted");
            assert!(!win.0.is_empty() && win.2.x0 > 0 && win.2.y0 > 0);
            let mut before = pattern(3, ctx.comp.width, ctx.comp.height);
            cpu.pipe().quantize(&mut before);
            let mut expected = before.clone();
            cpu.draw_layer_cpu(&cpu.eval_ctx(scene.cid, t).unwrap(), layer, &mut expected);
            cpu.pipe().quantize(&mut expected);
            assert!(expected.data != before.data);
            let mut e = Enc::new(&g.ctx);
            let mut original = g.ctx.upload_image(&before).unwrap();
            original.levels = cpu.pipe().levels;
            let mut result = original.clone();
            draw(&mut e, &r, &ctx, layer, &mut result, r.layer_opacity(&ctx, layer), win).unwrap();
            assert_eq!(result.levels, original.levels);
            let actual = e.download(&result).unwrap();
            assert!(e.download(&original).unwrap().data == before.data);
            let mut d = diff(&expected, &actual, tolerance(depth));
            d.quantized = depth != BitDepth::Bpc32;
            check(&format!("cropped adjustment {depth:?} {kind:?} {mode:?}"), Some(d), 0.0);
        }
    }
}

#[test]
fn only_a_private_working_canvas_can_take_a_patch_in_place() {
    let Some(g) = gpu() else { return };
    let mut enc = Enc::new(&g.ctx);
    let foreign = Enc::new(&g.ctx);
    let patch = g.ctx.upload_image(&Image::filled(5, 3, [1.0; 4])).unwrap();
    let blank = Image::new(19, 11);
    let mut expected = blank.clone();
    for y in 8..11 {
        for x in 14..19 {
            expected.set(x, y, [1.0; 4]);
        }
    }
    for state in ["private", "shared", "escaped", "upload", "foreign use", "clear"] {
        let mut canvas = match state {
            "upload" => g.ctx.upload_image(&blank).unwrap(),
            "clear" => enc.zeros(19, 11),
            _ => enc.image(19, 11),
        };
        let sibling = (state == "shared").then(|| canvas.clone());
        if state == "escaped" {
            canvas.escape();
        }
        if state == "foreign use" {
            foreign.uses(&canvas);
        }
        let prior = enc.crop(&canvas, 0, 0, 19, 11);
        let texture = canvas.texture.clone();
        canvas.levels = Some(255.0);
        enc.patch_canvas(&mut canvas, &patch, 14, 8);
        assert_eq!(texture == canvas.texture, state == "private", "{state}");
        assert_eq!(canvas.levels, None);
        assert!(enc.download(&prior).unwrap().data == blank.data);
        assert!(enc.download(&canvas).unwrap().data == expected.data);
        if let Some(held) = sibling {
            assert!(enc.download(&held).unwrap().data == blank.data);
        }
    }
}

#[test]
fn a_canvas_sized_masked_adjustment_uses_only_its_occupied_rectangle() {
    use effectcraft_keyframe::ShapePath;
    use effectcraft_project::MaskMode;
    use effectcraft_project::build::{self, Ids};

    let mut scene = Scene::new(BitDepth::Bpc32);
    let mut layer = scene.solid([1.0; 3], 97, 61);
    layer.switches.adjustment = true;
    let path = ShapePath::ellipse([63.0, 20.0], 16.0, 12.0);
    let mask = build::mask(&mut Ids(&mut scene.p.next_id), "Local mask", path, MaskMode::Add, [255, 255, 0]);
    layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    scene.effect(&mut layer, "ec.channel.invert", &[]);
    scene.push(layer);
    let r = Renderer::new(&scene.p, &Pattern, opts());
    let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    let (coverage, area, input) = window(&r, &ctx, layer).unwrap();
    assert_eq!(area, input);
    assert!(area.x0 > 0 && area.y0 > 0 && area.x1 < ctx.comp.width && area.y1 < ctx.comp.height);
    let mut expected = Image::filled(ctx.comp.width, ctx.comp.height, [0.0, 0.0, 0.0, 1.0]);
    r.draw_layer_cpu(&ctx, layer, &mut expected);
    assert!(expected.get(63, 20)[0] > 0.9);
    for y in 0..expected.height {
        for x in 0..expected.width {
            let alpha = coverage.get(i64::from(x) - i64::from(area.x0), i64::from(y) - i64::from(area.y0))[3];
            assert!((expected.get(x.into(), y.into())[0] - alpha).abs() < 1e-6, "mask at {x},{y}");
        }
    }
}

#[test]
fn contained_copies_and_padded_crops_overwrite_reused_texture_contents() {
    let Some(g) = gpu() else { return };
    let src = pattern(7, 53, 29);
    let up = g.ctx.upload_image(&src).unwrap();
    let mut enc = Enc::new(&g.ctx);
    for (x, y) in [(2, 5), (-7, 2), (40, 21), (12, 12), (0, -50)] {
        let image = enc.crop(&up, x, y, 23, 17);
        let actual = enc.download(&image).unwrap();
        assert!(actual.data == src.crop(x, y, 23, 17).data, "crop at {x},{y}");
    }
}

#[test]
fn full_white_adjustment_uses_only_positive_matte_landings() {
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        let mut scene = Scene::new(BitDepth::Bpc32);
        let mut m = scene.solid([0.9, 0.35, 0.2], 13, 9);
        m.switches.video = false;
        m.in_point = Tick::from_seconds_f64(0.25);
        set(&mut m, "transform/position", v3(94.25, 40.5));
        set(&mut m, "transform/rotation", n(17.0));
        set(&mut m, "transform/opacity", n(62.0));
        let provider = scene.push(m);
        let mut layer = scene.solid([0.0; 3], 97, 61);
        layer.switches.adjustment = true;
        layer.track_matte = Some(TrackMatte { layer: provider, kind });
        scene.effect(&mut layer, "ec.channel.invert", &[]);
        scene.push(layer);
        let r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() });
        for time in [Tick::ZERO, Tick::from_seconds_f64(0.5)] {
            let ctx = r.eval_ctx(scene.cid, time).unwrap();
            let layer = &ctx.comp.layers[0];
            let planned = window(&r, &ctx, layer);
            if matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted) {
                assert!(planned.is_none());
                continue;
            }
            let (mask, area, input) = planned.unwrap();
            assert_eq!(mask.is_empty(), time == Tick::ZERO);
            assert_eq!(area, input);
            if !mask.is_empty() {
                assert!(area.x0 > 0 && area.y0 > 0 && area.x1 == ctx.comp.width);
            }
            let mut expected = Image::filled(ctx.comp.width, ctx.comp.height, [0.0, 0.0, 0.0, 1.0]);
            r.draw_layer_cpu(&ctx, layer, &mut expected);
            for y in 0..expected.height {
                for x in 0..expected.width {
                    let k = mask.get(i64::from(x) - i64::from(area.x0), i64::from(y) - i64::from(area.y0))[3];
                    assert!((expected.get(x.into(), y.into())[0] - k).abs() < 1e-6, "{kind:?} at {x},{y}");
                }
            }
        }
    }
}

#[test]
fn packed_alpha_matches_texture_mix_and_accounts_for_odd_rows() {
    let Some(g) = gpu() else { return };
    let mut enc = Enc::new(&g.ctx);
    for (w, h) in [(1, 1), (3, 1), (1, 17), (37, 23)] {
        let mut mask = pattern(8, w, h);
        for (i, p) in mask.data.iter_mut().enumerate() {
            p[3] = [0.375, -0.25, 1.25, 0.0, 1.0][i % 5];
        }
        let before = g.ctx.transfer_stats();
        let alpha = upload_alpha(&enc, mask.clone()).unwrap();
        let after = g.ctx.transfer_stats();
        assert_eq!(after.uploads - before.uploads, 1);
        assert_eq!(after.upload_bytes - before.upload_bytes, u64::from((w * h * 4).max(16)));
        let texture = g.ctx.upload_image(&mask).unwrap();
        let backdrop = Image::filled(w, h, [0.25, 0.125, 0.5, 0.75]);
        let canvas = g.ctx.upload_image(&backdrop).unwrap();
        let area = PxRect { x0: 5, y0: 3, x1: 5 + w, y1: 3 + h };
        let padded_canvas = g.ctx.upload_image(&backdrop.crop(-5, -3, w + 5, h + 3)).unwrap();
        // Dyadic inputs isolate row addressing from rounding-boundary flips.
        let mut foreground = Image::filled(w, h, [0.25, 0.5, 0.0, 0.5]);
        if h > 1 {
            foreground.set(0, h - 1, [0.0; 4]);
        }
        let adjusted = g.ctx.upload_image(&foreground).unwrap();
        let padded_adjusted = g.ctx.upload_image(&foreground.crop(-1, -2, w + 4, h + 7)).unwrap();
        for mode in [BlendMode::Normal, BlendMode::Screen] {
            let opacity = 0.625;
            let reference = if mode == BlendMode::Normal {
                ops::adjust_mix(&mut enc, &canvas, &adjusted, &texture, opacity)
            } else {
                let iso = ops::matte(&mut enc, &adjusted, &texture, MatteKind::Alpha);
                ops::blend_full(&mut enc, &canvas, &iso, mode, opacity, 0, None)
            };
            for levels in [None, Some(255.0), Some(32768.0)] {
                let expected = match levels {
                    Some(v) => ops::quantize(&mut enc, &reference, v),
                    None => reference.clone(),
                };
                let patch = mix(&mut enc, (&padded_canvas, area), (&padded_adjusted, [1, 2]), &alpha, mode, opacity, levels);
                assert_eq!(patch.levels, levels);
                let expected = enc.download(&expected).unwrap();
                let actual = enc.download(&patch).unwrap();
                let d = diff(&expected, &actual, 1e-6);
                assert_eq!(d.over, 0, "{w}x{h} {mode:?} {levels:?}, worst {:?}", d.worst);
            }
        }
    }
}

#[test]
fn screen_overshoot_returns_the_unmodified_canvas_for_cpu_retry() {
    let Some(g) = gpu() else { return };
    let scene = scene(BitDepth::Bpc32, BlendMode::Screen, MatteKind::Alpha);
    let r = Renderer::new(&scene.p, &Pattern, opts());
    let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    let mut enc = Enc::new(&g.ctx);
    let before = pattern(6, ctx.comp.width, ctx.comp.height);
    let mut canvas = g.ctx.upload_image(&before).unwrap();
    let area = PxRect { x0: 31, y0: 22, x1: 32, y1: 23 };
    for k in [-0.01, 1.01, f32::NAN] {
        let mask = Image::filled(1, 1, [k; 4]);
        assert!(draw(&mut enc, &r, &ctx, layer, &mut canvas, 0.5, (mask, area, area)).is_none());
    }
    assert!(enc.download(&canvas).unwrap().data == before.data);
}

#[test]
fn export_walk_bounds_a_full_adjustment_by_its_matte_without_an_opt_in() {
    let Some(g) = gpu() else { return };
    let mut s = Scene::new(BitDepth::Bpc32);
    s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
    let backdrop = s.solid([0.0; 3], 97, 61);
    s.push(backdrop);
    let mut m = s.solid([1.0; 3], 13, 11);
    m.switches.video = false;
    set(&mut m, "transform/position", v3(42.5, 29.5));
    let provider = s.push(m);
    let mut layer = s.solid([1.0; 3], 97, 61);
    layer.switches.adjustment = true;
    layer.switches.motion_blur = true;
    layer.track_matte = Some(TrackMatte { layer: provider, kind: MatteKind::Alpha });
    s.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(2.0))]);
    s.effect(&mut layer, "ec.channel.invert", &[]);
    s.push(layer);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    // A non-strict export deliberately has no cache job number.
    r.gpu_export = true;
    let expected = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
    let prior = ops::MATTE_PIXELS.with(std::cell::Cell::get);
    let result = g.render(&r, s.cid, Tick::ZERO).unwrap();
    let matte_pixels = ops::MATTE_PIXELS.with(std::cell::Cell::get) - prior;
    assert!(result.get(42, 29)[0] > result.get(0, 0)[0]);
    check("automatic adjustment", Some(diff(&expected, &result, tolerance(BitDepth::Bpc32))), 0.0);
    if std::env::var_os("EFFECTCRAFT_GPU_ADJUST_CROP").is_none() {
        assert!(matte_pixels < result.data.len() as u64);
    }
}

#[test]
fn automatic_admission_avoids_running_sums_and_large_footprints() {
    for (size, effect, key, amount) in [
        ((13, 11), "ec.blur.gaussian", "blurriness", 8.0),
        ((13, 11), "ec.blur.fastbox", "radius", 2.0),
        ((97, 61), "ec.blur.gaussian", "blurriness", 2.0),
    ] {
        let mut s = Scene::new(BitDepth::Bpc32);
        let mut layer = s.solid([1.0; 3], size.0, size.1);
        layer.switches.adjustment = true;
        s.effect(&mut layer, effect, &[(key, n(amount))]);
        s.push(layer);
        let r = Renderer::new(&s.p, &Pattern, opts());
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        assert!(r.adjustment_window(&ctx, &ctx.comp.layers[0], (97, 61), true).is_err());
    }
}
