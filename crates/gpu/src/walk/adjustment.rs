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
    halo: u32,
    prefix: bool,
}

impl Reach {
    fn for_stack(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Self> {
        if r.depth() != 0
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
            if !crate::effects::supports(effect) {
                return None;
            }
            if effectcraft_render::cache::pointwise_effect(effect) && matches!(effect.as_str(), "ec.channel.invert" | "ec.color.levels" | "ec.color.tint") {
                continue;
            }
            // These kernels use exactly the radii in blur_reach. Do not
            // evaluate parameters of an unknown, potentially nonlocal effect.
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox") {
                return None;
            }
            let params = effectcraft_effects::flatten_params(group, &mut |p| ctx.value(layer, p));
            let scale = r.opts.scale;
            if effect == "ec.blur.fastbox" {
                let radius = params.f("radius") * scale;
                if !radius.is_finite() || radius.fract() != 0.0 || !params.f("iterations").is_finite() {
                    return None;
                }
                reach.prefix |= radius > 0.0;
            } else {
                let sigma = params.f("blurriness") * 0.5 * scale;
                if !sigma.is_finite() {
                    return None;
                }
                reach.prefix |= !effectcraft_raster::gaussian_is_exact(sigma, sigma);
            }
            reach.halo = reach.halo.checked_add(effectcraft_effects::blur_reach(effect, &params, scale)?)?;
        }
        Some(reach)
    }

    fn input(&self, covered: PxRect, (w, h): (u32, u32)) -> Option<PxRect> {
        // The horizontal box shader sums from x=0. Vertical passes restart
        // at blocks whose length depends on the radius. Preserve both starts
        // even for chains of different radii, including the sampled prefix
        // that supplies a later running sum.
        let start = |v: u32| if self.prefix { 0 } else { v.saturating_sub(self.halo) };
        let input = PxRect {
            x0: start(covered.x0),
            y0: start(covered.y0),
            x1: covered.x1.saturating_add(self.halo).min(w),
            y1: covered.y1.saturating_add(self.halo).min(h),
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
    if !opacity.is_finite() {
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
    let origin = [-f64::from(input.x0), -f64::from(input.y0)];
    let Some(adjusted) = super::adjusted(e, r, ctx, layer, &below, origin) else { return Some(None) };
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
