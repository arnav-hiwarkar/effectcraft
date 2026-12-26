//! A small adjustment writes inside its warped footprint and reads a possibly
//! larger part of the backdrop. Keep both rectangles in canvas coordinates.

use effectcraft_project::GroupKind;

use super::{Arc, BlendMode, Buf, Enc, EvalCtx, GpuImage, Image, Layer, Renderer, ops, place_uploaded, track_matte};

/// Share the CPU solid-grid proof. A failed probe must not run a stateful
/// placement expression twice, including through parents or collapsed comps.
pub(super) fn uniform(r: &Renderer, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> bool {
    r.depth() == 0
        && r.opts.roi.is_none()
        && r.opts.scale.is_finite()
        && r.opts.scale > 0.0
        && !layer.is_3d()
        && layer.parent.is_none()
        && !layer.props.any_prop(&mut |p| p.has_expression())
        && r.adjusts_all(ctx, layer, size)
}

/// The same parameters and dimensions as effects::gaussian. A running box
/// sum depends on the entire prefix through rounding, even beyond its taps.
fn reach(ctx: &EvalCtx, layer: &Layer, scale: f64) -> Option<[u32; 2]> {
    if !scale.is_finite() || scale <= 0.0 || layer.is_3d() || layer.blend_mode.is_stencil() {
        return None;
    }
    let Some(fx) = layer.effects().filter(|_| layer.switches.effects) else { return Some([0; 2]) };
    if fx.any_prop(&mut |p| p.has_expression()) {
        return None;
    }
    fx.groups().filter(|g| g.enabled).try_fold([0u32; 2], |[x, y], group| {
        let GroupKind::Effect { effect } = &group.kind else { return None };
        if effectcraft_render::cache::pointwise_effect(effect) || effectcraft_effects::audio_fx::is_audio_effect(effect) {
            return Some([x, y]);
        }
        // Both dst_findedges and its CPU fallback use a clamped 3x3 Sobel kernel.
        if effect == "ec.stylize.findedges" {
            return Some([x.checked_add(1)?, y.checked_add(1)?]);
        }
        if effect != "ec.blur.gaussian" {
            return None;
        }
        let params = effectcraft_effects::flatten_params(group, &mut |p| ctx.value(layer, p));
        let sigma = params.f("blurriness").max(0.0) * 0.5 * scale;
        if !effectcraft_raster::gaussian_is_exact(sigma, sigma) {
            return None;
        }
        let [dx, dy] = effectcraft_effects::blur_reach_xy(effect, &params, scale)?;
        Some([x.checked_add(dx)?, y.checked_add(dy)?])
    })
}

pub(super) struct Window {
    pub matte: GpuImage,
    pub origin: [u32; 2],
    halo: [u32; 2],
}

impl Window {
    /// The original placement is reused on refusal. In particular, don't
    /// evaluate expressions in the layer transform twice.
    pub(super) fn prepare(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, foot: &Arc<Buf>, canvas: &GpuImage) -> Option<Self> {
        let body = if foot.img.is_empty() {
            e.zeros(canvas.width, canvas.height)
        } else {
            let src = e.g.upload_buf(foot)?;
            let at = r.placement(ctx, layer, foot);
            if r.opts.roi.is_none()
                && let Some(body) = ops::Isolation::new(canvas, &src, &at, 1.0)
                && let Some(halo) = reach(ctx, layer, r.opts.scale)
            {
                let (origin, (w, h)) = body.window();
                let clear = e.image(w, h);
                let mut matte = body.draw(e, &clear, origin);
                if let Some((m, kind)) = r.track_matte(ctx, layer) {
                    let mask = track_window(e, r, ctx, m, canvas, &clear, origin)?;
                    if (mask.width, mask.height) != (w, h) {
                        // Restore the exterior without replaying either placement.
                        let full = e.image(canvas.width, canvas.height);
                        e.copy_into(&matte, &full, origin[0], origin[1]);
                        return Some(Self { matte: ops::matte(e, &full, &mask, kind), origin: [0; 2], halo: [0; 2] });
                    }
                    matte = ops::matte(e, &matte, &mask, kind);
                }
                log::trace!(target: "effectcraft_gpu", "adjustment {w}x{h} at {origin:?}, halo {halo:?} on {}x{}", canvas.width, canvas.height);
                return Some(Self { matte, origin, halo });
            }
            let clear = e.zeros(canvas.width, canvas.height);
            place_uploaded(e, &clear, &src, &at, BlendMode::Normal, 1.0, None)
        };
        let matte = track_matte(e, r, ctx, layer, body, None)?;
        Some(Self { matte, origin: [0; 2], halo: [0; 2] })
    }

    pub(super) fn backdrop(&self, e: &mut Enc, canvas: &GpuImage) -> (GpuImage, [u32; 2]) {
        let [x, y] = self.origin;
        let [rx, ry] = self.halo;
        let (left, top) = (x.saturating_sub(rx), y.saturating_sub(ry));
        let w = (x + self.matte.width).saturating_add(rx).min(canvas.width) - left;
        let h = (y + self.matte.height).saturating_add(ry).min(canvas.height) - top;
        let input = if (w, h) == (canvas.width, canvas.height) { canvas.clone() } else { e.crop(canvas, i64::from(left), i64::from(top), w, h) };
        (input, [left, top])
    }
}

// A nonfinite track factor can change even transparent black. When the
// track extends beyond the body, require finite inputs with ample room for
// bicubic overshoot, shutter accumulation and luminance arithmetic.
fn safe_exterior(img: &Image) -> bool {
    img.data.iter().flatten().all(|v| v.abs() <= f32::MAX / 1024.0)
}

/// Inversion can keep the entire body, including where the track is absent.
/// Render the track at its own shutter times into the body's window.
fn track_window(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    m: &Layer,
    canvas: &GpuImage,
    clear: &GpuImage,
    origin: [u32; 2],
) -> Option<GpuImage> {
    if !m.is_active_at(ctx.time) {
        return Some(clear.clone());
    }
    let Some(buf) = r.layer_buf(ctx, m) else { return Some(clear.clone()) };
    let opacity = ctx.opacity(m) as f32;
    if buf.img.is_empty() || opacity <= 0.0 {
        return Some(clear.clone());
    }
    let src = e.g.upload_buf(&buf)?;
    let at = r.placement(ctx, m, &buf);
    if opacity <= 1.0
        && let Some(track) = ops::Isolation::track(canvas, &src, &at, opacity)
    {
        let ([x, y], (w, h)) = track.window();
        let inside = x >= origin[0] && y >= origin[1] && x + w <= origin[0] + clear.width && y + h <= origin[1] + clear.height;
        if inside || safe_exterior(&buf.img) {
            return Some(track.draw(e, clear, origin));
        }
    }
    let blank = e.zeros(canvas.width, canvas.height);
    Some(place_uploaded(e, &blank, &src, &at, BlendMode::Normal, opacity, None))
}

#[cfg(test)]
mod tests {
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};
    use effectcraft_render::{Backend, RenderOpts};
    use effectcraft_time::Tick;

    use super::*;
    use crate::tests::{Pattern, Scene, check, compare_at, gpu, n, opts, set, v3};

    #[test]
    fn exterior_matte_guard_checks_rgb_and_alpha_including_last_pixel() {
        let mut img = Image::filled(17, 13, [-0.1, 1.25, 2.0, 0.5]);
        assert!(safe_exterior(&img));
        for (channel, value) in [f32::NAN, f32::INFINITY, -f32::MAX, f32::NEG_INFINITY].into_iter().enumerate() {
            img.data.last_mut().unwrap()[channel] = value;
            assert!(!safe_exterior(&img));
            img.data.last_mut().unwrap()[channel] = 0.0;
        }
    }

    #[test]
    fn uniform_solid_rejects_fractional_edges_and_track_mattes() {
        let mut scene = Scene::new(BitDepth::Bpc32);
        let mut layer = scene.solid([0.1; 3], 97, 61);
        layer.switches.adjustment = true;
        let track = scene.footage(9, 7);
        let id = scene.push(track);
        let r = Renderer::new(&scene.p, &Pattern, opts());
        let ctx = r.eval_ctx(scene.cid, Tick::ZERO).unwrap();
        set(&mut layer, "transform/position", v3(48.5, 30.5));
        assert!(uniform(&r, &ctx, &layer, (97, 61)));
        set(&mut layer, "transform/position", v3(48.75, 30.5));
        assert!(!uniform(&r, &ctx, &layer, (97, 61)));
        set(&mut layer, "transform/position", v3(48.5, 30.5));
        layer.track_matte = Some(TrackMatte { layer: id, kind: MatteKind::AlphaInverted });
        assert!(!uniform(&r, &ctx, &layer, (97, 61)));
    }

    #[test]
    fn sampled_halos_add_along_each_axis_and_running_sums_decline() {
        let mut scene = Scene::new(BitDepth::Bpc32);
        let mut layer = scene.solid([1.0; 3], 15, 9);
        layer.switches.adjustment = true;
        let support = |scene: &Scene, layer: &Layer, scale| {
            let r = Renderer::new(&scene.p, &Pattern, opts());
            reach(&r.eval_ctx(scene.cid, Tick::ZERO).unwrap(), layer, scale)
        };
        let horizontal = [("blurriness", n(4.0)), ("dimensions", Value::Enum(1))];
        scene.effect(&mut layer, "ec.blur.gaussian", &horizontal);
        let [x, y] = support(&scene, &layer, 1.0).unwrap();
        assert!(x > 0 && y == 0);
        scene.effect(&mut layer, "ec.color.tint", &[]);
        scene.effect(&mut layer, "ec.blur.gaussian", &horizontal);
        scene.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(4.0)), ("dimensions", Value::Enum(2))]);
        assert_eq!(support(&scene, &layer, 1.0), Some([x * 2, x]));
        scene.effect(&mut layer, "ec.stylize.findedges", &[]);
        assert_eq!(support(&scene, &layer, 1.0), Some([x * 2 + 1, x + 1]));
        assert_eq!(support(&scene, &layer, 1.5), None);
        layer.blend_mode = BlendMode::StencilAlpha;
        assert_eq!(support(&scene, &layer, 1.0), None);
        layer.blend_mode = BlendMode::Normal;
        scene.effect(&mut layer, "ec.stylize.glow", &[]);
        assert_eq!(support(&scene, &layer, 1.0), None);
    }

    #[test]
    fn clipped_adjustment_with_a_moving_matte_matches_dense_gpu_and_cpu() {
        let Some(device) = gpu() else { return };
        let mut e = Enc::new(device.context());
        let time = Tick::from_seconds_f64(0.25);
        for (mode, kind, depth) in [
            (BlendMode::Normal, MatteKind::LumaInverted, BitDepth::Bpc32),
            (BlendMode::Screen, MatteKind::Alpha, BitDepth::Bpc8),
        ] {
            let mut scene = Scene::new(depth);
            scene.p.comp_mut(scene.cid).unwrap().enable_motion_blur = true;
            let bg = scene.footage(97, 61);
            scene.push(bg);
            let mut track = scene.footage(97, 61);
            track.switches.video = false;
            track.switches.motion_blur = true;
            track.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(45.0, 30.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(52.0, 31.0))];
            let id = scene.push(track);
            let mut layer = scene.solid([1.0; 3], 15, 9);
            layer.switches.adjustment = true;
            layer.track_matte = Some(TrackMatte { layer: id, kind });
            layer.blend_mode = mode;
            set(&mut layer, "transform/position", v3(92.25, 31.5));
            set(&mut layer, "transform/opacity", n(73.0));
            scene.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(3.5))]);
            scene.effect(&mut layer, "ec.color.tint", &[("amount", n(73.0))]);
            if mode == BlendMode::Screen {
                scene.effect(&mut layer, "ec.stylize.findedges", &[]);
            }
            scene.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(5.0))]);
            let id = scene.push(layer);
            let mut img = Image::new(97, 61);
            for (i, px) in img.data.iter_mut().enumerate() {
                let a = (i % 19) as f32 / 18.0;
                *px = [a * (i % 7) as f32 / 6.0, a * 0.35, a * 0.9, a];
            }
            let input = device.context().upload_image(&img).unwrap();
            let mut draw = |roi| {
                let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, roi, ..opts() });
                r.accel = Some(device);
                let ctx = r.eval_ctx(scene.cid, time).unwrap();
                let adj = ctx.comp.layer(id).unwrap();
                let foot = r.adjustment_footprint(&ctx, adj).unwrap();
                let window = Window::prepare(&mut e, &r, &ctx, adj, &foot, &input).unwrap();
                assert_eq!(window.origin != [0, 0], roi.is_none());
                let mut canvas = input.clone();
                super::super::draw_adjustment(&mut e, &r, &ctx, adj, &mut canvas).unwrap();
                e.download(&canvas).unwrap()
            };
            // A full-size ROI disables just the local admission here. The
            // backdrop, sample coordinates and layer time are unchanged.
            let local = draw(None);
            let dense = draw(Some([0.0, 0.0, 97.0, 61.0]));
            assert_ne!(local, img);
            assert_eq!(local, dense);
            check("small adjustment with moving matte", compare_at(&scene, opts(), time), 0.0);
        }
    }
}
