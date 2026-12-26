//! Bound an adjustment's working textures without moving the sampling grid.
//! The placed footprint and the input of its effect stack are different
//! rectangles. Only the former is written back over the immutable canvas.

use effectcraft_color::BlendMode;
use effectcraft_project::{GroupKind, Layer, LayerSource};
use effectcraft_render::{EvalCtx, Renderer, color::PxRect};

use crate::context::{Enc, GpuImage};
use crate::ops;

#[derive(Default)]
struct Reach {
    halo: [u32; 2],
    prefix: [bool; 2],
}

impl Reach {
    fn for_stack(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Self> {
        if r.draws_into_parent()
            || !ctx.property_overrides.is_empty()
            || !ctx.media_overrides.is_empty()
            || r.opts.roi.is_some()
            || r.pipe().levels.is_none()
            || !r.opts.scale.is_finite()
            || r.opts.scale <= 0.0
            || !matches!(layer.source, LayerSource::Solid { .. })
            || !matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
            || layer.track_matte.is_some()
            || layer.is_3d()
            || layer.parent.is_some()
            || layer.switches.collapse
            || !layer.switches.effects
            || layer.props.any_prop(&mut |p| p.has_expression())
        {
            return None;
        }
        let mut reach = Self::default();
        let mut enabled = layer.effects()?.groups().filter(|g| g.enabled).peekable();
        enabled.peek()?;
        for group in enabled {
            let GroupKind::Effect { effect } = &group.kind else { return None };
            if !crate::effects::supports(effect) || r.active_accel().is_some_and(|a| !a.supports_effect(effect)) {
                return None;
            }
            if effectcraft_render::cache::pointwise_effect(effect) && matches!(effect.as_str(), "ec.channel.invert" | "ec.color.levels" | "ec.color.tint") {
                continue;
            }
            // These kernels use exactly the radii in blur_reach_xy. Do not
            // evaluate parameters of an unknown, potentially nonlocal effect.
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox") {
                return None;
            }
            let params = effectcraft_effects::flatten_params(group, &mut |p| ctx.value(layer, p));
            let scale = r.opts.scale;
            let margins = effectcraft_effects::blur_reach_xy(effect, &params, scale)?;
            let running = if effect == "ec.blur.fastbox" {
                if (params.f("radius") * scale).fract() != 0.0 {
                    return None;
                }
                true
            } else {
                let sigma = params.f("blurriness") * 0.5 * scale;
                !effectcraft_raster::gaussian_is_exact(sigma, sigma)
            };
            for (axis, margin) in margins.into_iter().enumerate() {
                reach.prefix[axis] |= running && margin > 0;
                reach.halo[axis] = reach.halo[axis].checked_add(margin)?;
            }
        }
        Some(reach)
    }

    fn input(&self, covered: PxRect, (w, h): (u32, u32)) -> Option<PxRect> {
        // The horizontal box shader sums from x=0. Vertical passes restart
        // at blocks whose length depends on the radius. Preserve both starts
        // even for chains of different radii, including the sampled prefix
        // that supplies a later running sum.
        let start = |v: u32, axis: usize| if self.prefix[axis] { 0 } else { v.saturating_sub(self.halo[axis]) };
        let input = PxRect {
            x0: start(covered.x0, 0),
            y0: start(covered.y0, 1),
            x1: covered.x1.saturating_add(self.halo[0]).min(w),
            y1: covered.y1.saturating_add(self.halo[1]).min(h),
        };
        let area = u64::from(input.x1 - input.x0) * u64::from(input.y1 - input.y0);
        (area < u64::from(w) * u64::from(h) / 2).then_some(input)
    }
}

/// None declines before any local dispatch. Some(None) is a failed GPU
/// attempt. The caller must then fall back with the original canvas.
pub(super) fn cropped(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    canvas: &GpuImage,
    footprint: ops::Isolation<'_>,
    opacity: f32,
) -> Option<Option<GpuImage>> {
    if !opacity.is_finite() || r.active_accel().is_none() {
        return None;
    }
    let reach = Reach::for_stack(r, ctx, layer)?;
    let covered = footprint.bounds();
    let input = reach.input(covered, (canvas.width, canvas.height))?;
    let (x, y) = (covered.x0, covered.y0);
    let (w, h) = (covered.x1 - x, covered.y1 - y);
    let (iw, ih) = (input.x1 - input.x0, input.y1 - input.y0);
    log::trace!(target: "effectcraft_gpu", "adjustment {w}x{h} at ({x},{y}), effect input {iw}x{ih} at ({},{})", input.x0, input.y0);
    let below = e.crop(canvas, i64::from(input.x0), i64::from(input.y0), iw, ih);
    let Some(adjusted) = super::adjusted(e, r, ctx, layer, &below, Some([input.x0, input.y0])) else {
        log::debug!(target: "effectcraft_gpu", "GPU adjustment crop declined, retrying the layer on the original canvas");
        return Some(None);
    };
    let patch = |e: &mut Enc, img: &GpuImage| {
        if covered == input { img.clone() } else { e.crop(img, i64::from(x - input.x0), i64::from(y - input.y0), w, h) }
    };
    let matte = footprint.draw_local(e);
    let adjusted = patch(e, &adjusted);
    let below = patch(e, &below);
    let local = super::mix(e, layer, &below, &adjusted, &matte, opacity);
    // Only inherit the quantized marker when the exterior is already
    // rounded. The ordinary layer loop otherwise rounds the whole result.
    let rounded = canvas.levels.filter(|&l| Some(l) == r.pipe().levels);
    let local = match rounded {
        Some(levels) => ops::quantize(e, &local, levels),
        None => local,
    };
    let mut result = e.scratch(canvas.width, canvas.height);
    e.copy_into(canvas, &result, 0, 0);
    e.copy_into(&local, &result, x, y);
    result.levels = rounded;
    Some(Some(result))
}

#[cfg(test)]
mod tests {
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};
    use effectcraft_render::{Backend, RenderOpts};
    use effectcraft_time::Tick;

    use super::*;
    use crate::tests::{Pattern, Scene, check, compare_at, gpu, n, opts, pattern, set, v3};
    use crate::walk;

    #[test]
    fn a_nested_adjustment_can_crop_its_own_canvas_but_not_the_parent() {
        use effectcraft_color::Label;
        use effectcraft_project::{ItemKind, build};

        for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
            let mut s = Scene::new(depth);
            let child = s.cid;
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut adj = s.solid([1.0; 3], 9, 7);
            adj.switches.adjustment = true;
            set(&mut adj, "transform/opacity", n(71.0));
            s.effect(&mut adj, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
            let id = s.push(adj);
            s.cid = s.p.add_item("Parent", Label::Sandstone, None, ItemKind::Comp(s.comp.clone().into()));
            let pre = build::layer(&mut s.p, &s.comp, "Child", LayerSource::Comp { item: child }, (97, 61), None);
            let pre_id = s.push(pre);
            let t = Tick::from_seconds_f64(0.2);
            let r = Renderer::new(&s.p, &Pattern, opts());
            let ctx = r.eval_ctx(s.cid, t).unwrap();
            let (sub, item, lt, _) = r.precomp_source(&ctx, ctx.comp.layer(pre_id).unwrap()).unwrap();
            let nested = sub.eval_ctx(item, lt).unwrap();
            assert!(Reach::for_stack(&sub, &nested, nested.comp.layer(id).unwrap()).is_some());
            check("nested adjustment", compare_at(&s, opts(), t), 0.0);

            s.p.comp_mut(s.cid).unwrap().layer_mut(pre_id).unwrap().switches.collapse = true;
            let r = Renderer::new(&s.p, &Pattern, opts());
            let ctx = r.eval_ctx(s.cid, t).unwrap();
            let pre = ctx.comp.layer(pre_id).unwrap();
            let collapsed = r.collapsed(&ctx, pre).unwrap();
            let (sub, nested) = r.collapse_into(&ctx, pre, &collapsed, 1.0).unwrap();
            assert!(Reach::for_stack(&sub, &nested, nested.comp.layer(id).unwrap()).is_none());
        }
    }

    #[test]
    fn adjustment_inputs_preserve_box_prefixes_and_reject_ambiguous_stacks() {
        let mut s = Scene::new(BitDepth::Bpc8);
        let mut layer = s.solid([1.0; 3], 8, 6);
        layer.switches.adjustment = true;
        s.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(2.0))]);
        s.effect(&mut layer, "ec.blur.gaussian", &[("blurriness", n(4.0))]);
        let r = Renderer::new(&s.p, &Pattern, opts());
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let covered = PxRect { x0: 24, y0: 23, x1: 42, y1: 39 };
        let input = Reach::for_stack(&r, &ctx, &layer).unwrap().input(covered, (200, 100)).unwrap();
        // Both sampled kernels contribute, even though neither sees the
        // other's input directly.
        assert!(input.x0 > 0 && covered.x0 - input.x0 >= 3 + 6);
        assert!(input.y1 - covered.y1 >= 3 + 6);
        let mut fractional = layer.clone();
        let mut horizontal = layer.clone();
        s.effect(&mut horizontal, "ec.blur.fastbox", &[("radius", n(2.0)), ("dimensions", Value::Enum(1))]);
        s.effect(&mut fractional, "ec.blur.fastbox", &[("radius", n(1.5))]);
        s.effect(&mut layer, "ec.blur.fastbox", &[("radius", n(2.0)), ("iterations", n(3.0))]);
        let r = Renderer::new(&s.p, &Pattern, opts());
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let plan = |l: &Layer| Reach::for_stack(&r, &ctx, l);
        assert!(plan(&fractional).is_none());
        let strip = plan(&horizontal).unwrap().input(covered, (200, 100)).unwrap();
        assert!(strip.x0 < input.x0 && strip.x1 > input.x1);
        assert_eq!((strip.y0, strip.y1), (input.y0, input.y1));
        let reach = plan(&layer).unwrap();
        let prefix = reach.input(covered, (200, 100)).unwrap();
        assert_eq!((prefix.x0, prefix.y0), (0, 0));
        assert!(prefix.x1 >= input.x1 + 6 && prefix.y1 >= input.y1 + 6);
        assert!(reach.input(PxRect { x0: 180, y0: 80, x1: 199, y1: 100 }, (200, 100)).is_none());
        layer.blend_mode = BlendMode::StencilAlpha;
        assert!(plan(&layer).is_none());
        layer.blend_mode = BlendMode::Normal;
        layer.track_matte = Some(TrackMatte { layer: fractional.id, kind: MatteKind::AlphaInverted });
        assert!(plan(&layer).is_none());
    }

    #[test]
    fn adjustment_crops_match_whole_gpu_layers_on_odd_alpha_canvases() {
        let Some(g) = gpu() else { return };
        let t = Tick::from_seconds_f64(0.2);
        for (effect, params, mode, depth, edge) in [
            ("ec.channel.invert", vec![], BlendMode::Normal, BitDepth::Bpc8, true),
            ("ec.color.levels", vec![("gamma", n(1.6))], BlendMode::Screen, BitDepth::Bpc16, false),
            ("ec.blur.gaussian", vec![("blurriness", n(3.0))], BlendMode::Screen, BitDepth::Bpc8, true),
            ("ec.blur.gaussian", vec![("blurriness", n(8.0))], BlendMode::Normal, BitDepth::Bpc16, false),
            ("ec.blur.gaussian", vec![("blurriness", n(8.0)), ("dimensions", Value::Enum(2))], BlendMode::Screen, BitDepth::Bpc8, true),
            ("ec.blur.fastbox", vec![("radius", n(2.0)), ("dimensions", Value::Enum(1))], BlendMode::Normal, BitDepth::Bpc16, false),
            ("ec.blur.fastbox", vec![("radius", n(2.0)), ("iterations", n(2.0))], BlendMode::Normal, BitDepth::Bpc8, false),
        ] {
            let mut s = Scene::new(depth);
            let bg = s.footage(97, 61);
            s.push(bg);
            let mut adj = s.solid([1.0; 3], 8, 6);
            adj.switches.adjustment = true;
            adj.blend_mode = mode;
            set(&mut adj, "transform/opacity", n(67.0));
            if edge {
                set(&mut adj, "transform/position", v3(94.25, 32.5));
            } else {
                s.p.comp_mut(s.cid).unwrap().enable_motion_blur = true;
                adj.switches.motion_blur = true;
                adj.props.prop_mut("transform/position").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, v3(14.0, 10.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(28.0, 22.0))];
            }
            s.effect(&mut adj, effect, &params);
            let id = s.push(adj);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let ctx = r.eval_ctx(s.cid, t).unwrap();
            let layer = ctx.comp.layer(id).unwrap();
            let mut e = Enc::new(g.context());
            let raw = g.context().upload_image(&pattern(13, 97, 61)).unwrap();
            let levels = r.pipe().levels.unwrap();
            let canvas = ops::quantize(&mut e, &raw, levels);
            let foot = r.adjustment_footprint(&ctx, layer).unwrap();
            let src = g.context().upload_buf(&foot).unwrap();
            let at = r.placement(&ctx, layer, &foot);
            let opacity = r.layer_opacity(&ctx, layer);
            let clear = e.zeros(97, 61);
            let matte = walk::place_uploaded(&mut e, &clear, &src, &at, BlendMode::Normal, 1.0, None);
            let adjusted = walk::adjusted(&mut e, &r, &ctx, layer, &canvas, None).unwrap();
            let full = walk::mix(&mut e, layer, &canvas, &adjusted, &matte, opacity);
            let full = ops::quantize(&mut e, &full, levels);
            let window = ops::Isolation::new(&canvas, &src, &at, 1.0).unwrap();
            let local = cropped(&mut e, &r, &ctx, layer, &canvas, window, opacity).expect("must take the crop").unwrap();
            let expected = e.download(&full).unwrap();
            let actual = e.download(&local).unwrap();
            assert_eq!(actual.data.len(), expected.data.len());
            for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "{effect} at pixel {i}");
            }
            check(effect, compare_at(&s, opts(), t), 0.0);
        }
    }
}
