//! Layers that need no drawing because nothing of them can be seen: those under a solid that hides
//! the whole canvas, and those that land outside the frame with all their effects add around them.

use effectcraft_geom::Vec2;
use effectcraft_project::GroupKind;

use super::{BlendMode, Buf, EvalCtx, Image, Layer, LayerSource, Quality, Renderer, styles, vec2};
use crate::frames::content_bounds;

/// Can where the layer lies and what it shows be asked for ahead of drawing it? An expression may keep
/// state, so the values of one are not asked for twice.
fn settled(ctx: &EvalCtx, layer: &Layer) -> bool {
    if layer.props.any_prop(&mut |p| p.has_expression()) {
        return false;
    }
    let mut above = layer.parent;
    for _ in 0..ctx.comp.layers.len() {
        let Some(parent) = above.and_then(|id| ctx.comp.layer(id)) else { return true };
        if parent.transform().is_some_and(|tr| tr.any_prop(&mut |p| p.has_expression())) {
            return false;
        }
        above = parent.parent;
    }
    false
}

/// Room beyond what a layer is known to paint, in output pixels: how far an effect reaches differs a
/// little between resolutions and compositors.
const SLACK: f64 = 16.0;

/// The rectangle `[x0, y0, x1, y1]` around `points`. `None` when one is nowhere finite.
fn bounds(points: impl IntoIterator<Item = Vec2>) -> Option<[f64; 4]> {
    let around = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    points.into_iter().try_fold(around, |[x0, y0, x1, y1], p| {
        (p.x.is_finite() && p.y.is_finite()).then(|| [x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y)])
    })
}

fn has_effects(layer: &Layer) -> bool {
    layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled))
}

impl Renderer<'_> {
    /// How many of the `visible` layers (bottom first) are hidden by one above them on a canvas of
    /// `size`. A strict export still draws the ones that must fail it when their footage is missing.
    pub fn covered_below(&self, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32)) -> usize {
        // (a profile lists every layer)
        if self.profile.is_some() || self.collapse3d.is_some() || !ctx.media_overrides.is_empty() {
            return 0;
        }
        let topmost = |end: usize| visible.iter().take(end).rposition(|l| self.hides_canvas(ctx, l, size)).unwrap_or(0);
        let top = topmost(visible.len());
        if top == 0 || !self.must_read(ctx.comp_id) {
            return top;
        }
        match visible.iter().position(|l| self.may_need_footage(ctx, l)) {
            Some(first) if first < top => topmost(first + 1),
            _ => top,
        }
    }

    /// Is `layer` an opaque solid drawn plainly over every pixel of the canvas?
    fn hides_canvas(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> bool {
        matches!(layer.source, LayerSource::Solid { .. })
            && !layer.switches.adjustment
            && !layer.is_3d()
            && layer.blend_mode == BlendMode::Normal
            && !layer.preserve_transparency
            && !has_effects(layer)
            && self.quality(layer) != Quality::Wireframe
            && self.could_span(ctx, layer, size)
            && settled(ctx, layer)
            && !styles::active(ctx, layer)
            && self.layer_opacity(ctx, layer) >= 1.0
            && self.adjusts_all(ctx, layer, size)
    }

    /// Is the solid as large as the canvas at all? Most are not, and need no closer look.
    fn could_span(&self, ctx: &EvalCtx, layer: &Layer, (width, height): (u32, u32)) -> bool {
        let (w, h) = ctx.source_size(layer);
        let spans = |solid: u32, canvas: u32| f64::from(solid) * self.opts.scale + 1.0 >= f64::from(canvas);
        spans(w, width) && spans(h, height)
    }

    fn reads_footage(&self, layer: &Layer) -> bool {
        match layer.source {
            LayerSource::Footage { .. } => true,
            LayerSource::Comp { item } => self.must_read(item),
            _ => false,
        }
    }

    /// Could drawing `layer` read footage, its own or another layer's?
    fn may_need_footage(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.reads_footage(layer)
            || self.track_matte(ctx, layer).is_some_and(|(m, _)| self.reads_footage(m))
            || layer.props.any_prop(&mut |p| p.has_expression())
            || has_effects(layer) && self.spread(ctx, layer).is_none()
    }

    /// How far around its picture the layer's effects paint, in layer pixels at most. `None`: anywhere,
    /// or it is not known. Not for a layer with expressions ([`settled`]).
    fn spread(&self, ctx: &EvalCtx, layer: &Layer) -> Option<f64> {
        let Some(fx) = layer.effects().filter(|_| layer.switches.effects) else { return Some(0.0) };
        fx.groups().filter(|g| g.enabled).try_fold(0.0, |spread, g| {
            let GroupKind::Effect { effect } = &g.kind else { return None };
            let spec = effectcraft_effects::find(effect)?;
            let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
            let more = match spec.id {
                "ec.perspective.dropshadow" => f64::from(effectcraft_effects::drop_shadow_pad(params.f("distance").abs(), params.f("softness").abs())),
                "ec.generate.fill" if spec.skips_cover_for(|| params.clone()) => 0.0,
                id => f64::from(effectcraft_effects::blur_reach(id, &params, 1.0)?),
            };
            Some(spread + more)
        })
    }

    /// Does all that `layer` paints land outside a canvas of `size`? Only asked where drawing it would
    /// cost something: a plain solid, or a shape without effects, is cut to the canvas anyway.
    pub fn out_of_sight(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> bool {
        let costly = match layer.source {
            LayerSource::Comp { item } => !layer.switches.collapse && self.proxy_for(item).is_none() && !self.must_read(item),
            LayerSource::Solid { .. } => has_effects(layer) || self.blurred(ctx, layer),
            // (its paths may move within the shutter)
            LayerSource::Shape => has_effects(layer) && !self.blurred(ctx, layer),
            _ => false,
        };
        // An empty stencil still clears what is below it.
        if !costly
            || self.profile.is_some()
            || layer.switches.adjustment
            || layer.is_3d()
            || layer.blend_mode.is_stencil()
            || !ctx.media_overrides.is_empty()
            || styles::active(ctx, layer)
            || self.vector_failure.is_some() && self.track_matte(ctx, layer).is_some_and(|(m, _)| self.reads_footage(m))
        {
            return false;
        }
        let Some((picture, w, h)) = settled(ctx, layer).then(|| self.painted(ctx, layer)).flatten() else { return false };
        let outside = |samples: usize| {
            let at = self.placement_at(ctx, layer, &picture, samples);
            let corners = at.matrices.iter().flat_map(|m| [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| m.apply(vec2(x, y))));
            bounds(corners).is_some_and(|[x0, y0, x1, y1]| {
                x1 < -SLACK || y1 < -SLACK || x0 > f64::from(size.0) + SLACK || y0 > f64::from(size.1) + SLACK
            })
        };
        // One in sight at the frame's own time is drawn, without a look at the rest of its shutter.
        outside(1) && (!self.blurred(ctx, layer) || outside(self.mb_samples(ctx, layer, &picture)))
    }

    /// The most `layer` paints before it is placed: a buffer without pixels, with its width and height.
    fn painted(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(Buf, f64, f64)> {
        let around = 2.0 * self.spread(ctx, layer)?;
        let mut area = content_bounds(ctx, layer)?;
        if ctx.effects_in_comp(layer) {
            // The effects run on the shape as it lies in the comp.
            let m = self.layer_to_comp(ctx, layer).0;
            let [x0, y0, x1, y1] = area;
            area = bounds([(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| m.apply(vec2(x, y))))?;
        }
        let [x0, y0, x1, y1] = area;
        let (w, h) = ((x1 - x0 + 2.0 * around).ceil(), (y1 - y0 + 2.0 * around).ceil());
        let known = [x0, y0, w, h].iter().all(|v| v.is_finite()) && w.max(h) < f64::from(u32::MAX);
        // Placing only reads the buffer's size, offset and scale.
        let img = Image { width: w as u32, height: h as u32, data: vec![] };
        known.then(|| (Buf { img, offset: [around - x0, around - y0], scale: 1.0 }, w, h))
    }
}
