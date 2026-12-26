//! Bound an adjustment's working textures without moving the sampling grid.
//! The placed footprint and the input of its effect stack are different
//! rectangles. Only the former is committed after the full stack succeeds.

use effectcraft_color::BlendMode;
use effectcraft_project::{GroupKind, Layer, LayerSource};
use effectcraft_render::{EvalCtx, Renderer, color::PxRect};

use crate::context::{Enc, GpuImage};
use crate::ops;

#[derive(Default)]
struct Reach {
    halo: [u32; 2],
    from_left: bool,
    rows: Rows,
}

#[derive(Default)]
enum Rows {
    #[default]
    Sampled,
    Aligned { block: u32, extra: u32 },
    FromTop,
}

impl Rows {
    fn add_passes(&mut self, radius: usize, count: u32) {
        if radius == 0 {
            return;
        }
        // At row y the sum starts at floor(y / block) * block.
        // Besides the radius, at most block - 1 earlier rows can
        // influence its rounding. Account for this at every pass.
        let block = crate::effects::vertical_box_block(radius);
        let prior = match *self {
            Self::Sampled => 0,
            Self::Aligned { block: b, extra } if b == block => extra,
            _ => {
                *self = Self::FromTop;
                return;
            }
        };
        *self = Self::Aligned { block, extra: prior.saturating_add((block - 1).saturating_mul(count)) };
    }

    fn start(&self, top: u32) -> u32 {
        match *self {
            Self::Sampled => top,
            Self::Aligned { block, extra } => top.saturating_sub(extra) / block * block,
            Self::FromTop => 0,
        }
    }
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
            if effect == "ec.blur.fastbox" {
                let radius = params.f("radius") * scale;
                if radius.fract() != 0.0 {
                    return None;
                }
                reach.from_left |= margins[0] > 0;
                if margins[1] > 0 {
                    reach.rows.add_passes(radius as usize, params.f("iterations").round().clamp(1.0, 50.0) as u32);
                }
            } else {
                let sigma = params.f("blurriness") * 0.5 * scale;
                if !effectcraft_raster::gaussian_is_exact(sigma, sigma) {
                    reach.from_left |= margins[0] > 0;
                    if margins[1] > 0 {
                        for radius in effectcraft_raster::box_radii(sigma, 3) {
                            reach.rows.add_passes(radius, 1);
                        }
                    }
                }
            }
            for (axis, margin) in margins.into_iter().enumerate() {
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
        let input = PxRect {
            x0: if self.from_left { 0 } else { covered.x0.saturating_sub(self.halo[0]) },
            y0: self.rows.start(covered.y0.saturating_sub(self.halo[1])),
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
    canvas: &mut GpuImage,
    footprint: ops::Isolation<'_>,
    opacity: f32,
) -> Option<Option<()>> {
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
    e.patch_canvas(canvas, &local, x, y);
    Some(Some(()))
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
        let lower = PxRect { x0: 3760, y0: 2080, x1: 3840, y1: 2160 };
        let strip = reach.input(lower, (3840, 2160)).unwrap();
        assert_eq!(strip.x0, 0);
        assert!(strip.y0 > 0 && strip.y0 < lower.y0);
        assert!(strip.y0.is_multiple_of(crate::effects::vertical_box_block(2)));
        let mut mixed = reach;
        mixed.rows.add_passes(17, 1);
        assert!(mixed.input(lower, (3840, 2160)).is_none());
        layer.blend_mode = BlendMode::StencilAlpha;
        assert!(plan(&layer).is_none());
        layer.blend_mode = BlendMode::Normal;
        layer.track_matte = Some(TrackMatte { layer: fractional.id, kind: MatteKind::AlphaInverted });
        assert!(plan(&layer).is_none());
    }

    #[test]
    fn lower_adjustment_retains_the_vertical_sum_phase_through_multiple_effects() {
        let Some(g) = gpu() else { return };
        let mut s = Scene::new(BitDepth::Bpc16);
        s.comp.height = 639;
        s.p.comp_mut(s.cid).unwrap().height = s.comp.height;
        let mut adj = s.solid([1.0; 3], 9, 7);
        adj.switches.adjustment = true;
        set(&mut adj, "transform/position", v3(58.25, 544.5));
        s.effect(&mut adj, "ec.blur.gaussian", &[("blurriness", n(3.0))]);
        s.effect(&mut adj, "ec.blur.gaussian", &[("blurriness", n(8.0))]);
        s.effect(&mut adj, "ec.blur.fastbox", &[("radius", n(2.0)), ("iterations", n(2.0))]);
        let id = s.push(adj);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        let ctx = r.eval_ctx(s.cid, Tick::ZERO).unwrap();
        let layer = ctx.comp.layer(id).unwrap();
        let mut e = Enc::new(g.context());
        let raw = g.context().upload_image(&pattern(21, 97, 639)).unwrap();
        let levels = r.pipe().levels.unwrap();
        let mut canvas = ops::quantize(&mut e, &raw, levels);
        let foot = r.adjustment_footprint(&ctx, layer).unwrap();
        let src = g.context().upload_buf(&foot).unwrap();
        let at = r.placement(&ctx, layer, &foot);
        let window = ops::Isolation::new(&canvas, &src, &at, 1.0).unwrap();
        let input = Reach::for_stack(&r, &ctx, layer).unwrap().input(window.bounds(), (97, 639)).unwrap();
        assert!(input.y0 > 0, "must exercise a translated vertical sum");
        let clear = e.zeros(97, 639);
        let matte = walk::place_uploaded(&mut e, &clear, &src, &at, BlendMode::Normal, 1.0, None);
        let adjusted = walk::adjusted(&mut e, &r, &ctx, layer, &canvas, None).unwrap();
        let full = walk::mix(&mut e, layer, &canvas, &adjusted, &matte, 0.83);
        let full = ops::quantize(&mut e, &full, levels);
        cropped(&mut e, &r, &ctx, layer, &mut canvas, window, 0.83).unwrap().unwrap();
        let expected = e.download(&full).unwrap();
        let actual = e.download(&canvas).unwrap();
        assert_eq!(actual.data.len(), expected.data.len());
        for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "vertical sum at pixel {i}");
        }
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
            let mut canvas = ops::quantize(&mut e, &raw, levels);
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
            cropped(&mut e, &r, &ctx, layer, &mut canvas, window, opacity).expect("must take the crop").unwrap();
            let expected = e.download(&full).unwrap();
            let actual = e.download(&canvas).unwrap();
            assert_eq!(actual.data.len(), expected.data.len());
            for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "{effect} at pixel {i}");
            }
            check(effect, compare_at(&s, opts(), t), 0.0);
        }
    }
}
