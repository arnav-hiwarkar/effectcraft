//! Layers that need no drawing because nothing of them can be seen: those under a solid or footage
//! that hides the whole canvas, and those that land outside the frame with all their effects add
//! around them.

use effectcraft_geom::Vec2;
use effectcraft_project::{AlphaMode, GroupKind, ItemId, ItemKind};
use effectcraft_raster::Sampling;
use rayon::prelude::*;

use super::{Arc, BlendMode, Buf, Canvas, EvalCtx, Layer, LayerSource, Quality, Region, Renderer, SourceWindow, styles, vec2};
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
    points
        .into_iter()
        .try_fold(around, |[x0, y0, x1, y1], p| (p.x.is_finite() && p.y.is_finite()).then(|| [x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y)]))
}

fn has_effects(layer: &Layer) -> bool {
    layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled))
}

/// The picture of a precomp layer, drawn before the layers below it to see whether it hides them.
/// It is what the layer is drawn with either way.
pub(crate) struct PrecompCover<'a> {
    pub layer: &'a Layer,
    /// How many of the visible layers lie below.
    pub hidden: usize,
    /// Each pixel of the canvas gets an opaque one of the picture.
    pub opaque: bool,
    body: Arc<Buf>,
    key: Option<u64>,
}

impl Renderer<'_> {
    /// How many of the `visible` layers (bottom first) are hidden by a solid above them on a canvas of
    /// `size`. Whoever leaves them out calls [`Self::read_hidden`] for them.
    pub fn covered_below(&self, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32)) -> usize {
        let single = self.topmost_cover(ctx, visible, |_, l| self.hides_canvas(ctx, l, size));
        // A full-sized base can itself sit below the expensive layer.
        // Only examine the stack still visible after that first cut.
        let Some(first) = self.panel_cover(ctx, &visible[single..], size) else { return single };
        // Strict reads can veto the higher cut while the lower one
        // remains safe. Keep every panel in the live drawing order.
        self.topmost_cover(ctx, visible, |i, _| i == single + first).max(single)
    }

    /// [`Self::covered_below`] for footage without transparency. That its picture is there is not known
    /// yet: only once it is may the layers below be left out. `exact`: only where it lies so that each
    /// pixel of the canvas is surely opaque, for a caller that cannot look at them afterwards.
    pub fn covered_by_footage(&self, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32), exact: bool) -> usize {
        self.topmost_cover(ctx, visible, |_, l| self.footage_may_hide(ctx, l, size, exact))
    }

    /// The topmost layer that `hides` those below it, and may: a strict export still draws the ones
    /// that could fail it in another way than by footage of their own, which is read without them.
    fn topmost_cover(&self, ctx: &EvalCtx, visible: &[&Layer], hides: impl Fn(usize, &Layer) -> bool) -> usize {
        // (a profile lists every layer)
        if self.profile.is_some() || self.collapse3d.is_some() || !ctx.media_overrides.is_empty() {
            return 0;
        }
        let topmost = |end: usize| visible.iter().take(end).enumerate().rposition(|(i, l)| hides(i, l)).unwrap_or(0);
        let top = topmost(visible.len());
        if top == 0 {
            return 0;
        }
        // A hidden expression can still affect later evaluations.
        if visible[..top].iter().any(|l| self.evaluates(ctx, l)) {
            return 0;
        }
        if !self.must_read(ctx.comp_id) {
            return top;
        }
        match visible.iter().position(|l| self.may_need_footage(ctx, l)) {
            Some(first) if first < top => topmost(first + 1),
            _ => top,
        }
    }

    /// Could drawing `layer` evaluate an expression: its own, its matte's, or one in a comp that either
    /// shows? An export always has an expression host, so that there is one says nothing.
    fn evaluates(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        let shows = |l: &Layer| !settled(ctx, l) || matches!(l.source, LayerSource::Comp { item } if self.has_expressions(item));
        self.expr.is_some() && (shows(layer) || self.track_matte(ctx, layer).is_some_and(|(m, _)| m.track_matte.is_some() || shows(m)))
    }

    /// Is there an expression in `comp` or a comp inside it?
    fn has_expressions(&self, comp: ItemId) -> bool {
        self.any_inside(comp, |l| l.props.any_prop(&mut |p| p.has_expression()))
    }

    /// Is there a layer that `is` so in `comp` or a comp inside it?
    fn any_inside(&self, comp: ItemId, is: impl Fn(&Layer) -> bool) -> bool {
        let mut seen = std::collections::HashSet::from([comp]);
        let mut todo = vec![comp];
        while let Some(comp) = todo.pop() {
            for l in self.project.comp(comp).iter().flat_map(|c| &c.layers) {
                if is(l) {
                    return true;
                }
                if let LayerSource::Comp { item } = l.source
                    && seen.insert(item)
                {
                    todo.push(item);
                }
            }
        }
        false
    }

    /// Read the footage of `hidden` layers that are not drawn, in a strict export: it fails when a
    /// movie or vector picture is missing, seen or not.
    pub fn read_hidden(&self, ctx: &EvalCtx, hidden: &[&Layer]) {
        if self.vector_failure.is_none() {
            return;
        }
        for layer in hidden {
            let LayerSource::Footage { item } = layer.source else { continue };
            if !self.fails_unread(item) || self.layer_opacity(ctx, layer) <= 0.0 {
                continue;
            }
            // The decoded frame is enough. Without one, the usual read tries again and notes the failure.
            if self.movie_levels(ctx, layer).is_none() && self.footage_picture(ctx, layer).is_none() {
                let _ = self.source(ctx, layer);
            }
        }
    }

    /// Is `layer` an opaque solid drawn plainly over every pixel of the canvas?
    fn hides_canvas(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> bool {
        matches!(layer.source, LayerSource::Solid { .. })
            && self.could_span(ctx, layer, size)
            && self.drawn_plainly(ctx, layer)
            && self.adjusts_all(ctx, layer, size)
    }

    /// A mixed stack can hide all of a blur (including its halo), matte
    /// or precomp behind several panels. Model everything below them as
    /// one canvas-sized writer. No effect or blend may intervene.
    fn panel_cover(&self, ctx: &EvalCtx, visible: &[&Layer], (width, height): (u32, u32)) -> Option<usize> {
        use crate::color::PxRect;

        if self.opts.backend != crate::Backend::Cpu
            || self.job.is_none()
            || !self.top
            || self.depth != 0
            || self.profile.is_some()
            || self.collapse3d.is_some()
            || !ctx.media_overrides.is_empty()
            || self.part.is_some()
            || self.opacity_mul != 1.0
            || self.pipe.levels.is_none()
            || !(3..=64).contains(&visible.len())
        {
            return None;
        }
        // Look only a bounded distance down from the front. Do not turn
        // a crowded composition into an extra full stack walk per sample.
        let base = visible.len().saturating_sub(9);
        let backdrop = visible[base..].iter().rposition(|l| matches!(l.source, LayerSource::Comp { .. }) || l.track_matte.is_some() || has_effects(l));
        // A plain shape can require rasterization even without an effect.
        // Try the bottom of the window only when no earlier candidate won.
        // The full-canvas proof needs no estimate of the shape's bounds.
        let first = match backdrop {
            Some(i) => base + i + 1,
            None if matches!(visible[base].source, LayerSource::Shape) => base + 1,
            None => return None,
        };
        let panels = visible.get(first..)?;
        if panels.len() < 2 {
            return None;
        }
        // A keyed panel can close a seam for just one sample. Limit the
        // experiment to a single independent shape with no other inputs.
        // Both panels still need settled values, no shutter and exact
        // whole-pixel placement at this tick. Never reuse the previous cut.
        let shape = visible[0];
        let allow_keys = self.animated_panel_cover
            && first == 1
            && panels.len() == 2
            && matches!(shape.source, LayerSource::Shape)
            && self.independent_2d(ctx, shape)
            && shape.track_matte.is_none()
            && shape.layer_styles().is_none()
            && !shape.switches.adjustment
            && !has_effects(shape)
            && settled(ctx, shape);
        let mut rects = [PxRect { x0: 0, y0: 0, x1: width, y1: height }; 9];
        let mut count = 1;
        let mut area = 0_u64;
        for layer in panels.iter().take(8) {
            let LayerSource::Solid { item } = layer.source else { break };
            if self.proxy_for(item).is_some()
                || layer.track_matte.is_some()
                || layer.switches.collapse
                || layer.switches.motion_blur
                || (!allow_keys && layer.props.any_animated())
                || !self.drawn_plainly(ctx, layer)
                || self.layer_opacity(ctx, layer) != 1.0
            {
                break;
            }
            let grid = self.solid_grid(layer)?;
            if !self.independent_2d(ctx, layer)
                || !layer.masks()?.children.is_empty()
                || layer.layer_styles().is_some()
                || !layer.effects()?.children.is_empty()
            {
                break;
            }
            let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
            let m = self.window_matrix(ctx, layer, window);
            if !m.is_affine() || !super::whole_pixel_shift(&m) {
                break;
            }
            let (x, y) = (m.0[0][2], m.0[1][2]);
            let edge = |start: f64, extent: u32, limit: u32| (start + f64::from(extent)).clamp(0.0, f64::from(limit)) as u32;
            let rect = PxRect { x0: edge(x, 0, width), y0: edge(y, 0, height), x1: edge(x, grid.width, width), y1: edge(y, grid.height, height) };
            area = area.saturating_add(u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0));
            rects[count] = rect;
            count += 1;
        }
        if count < 3 || area < u64::from(width) * u64::from(height) {
            return None;
        }
        (crate::pipeline::opaque_writers(&rects[..count])? & 1 == 0).then_some(first)
    }

    /// Would the picture of footage `layer`, once read, hide the canvas?
    fn footage_may_hide(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32), exact: bool) -> bool {
        let LayerSource::Footage { item } = layer.source else { return false };
        let Some(ItemKind::Footage(f)) = self.project.item(item).map(|i| &i.kind) else { return false };
        f.has_video
            && !f.missing
            && f.alpha == AlphaMode::Ignore
            && !f.invert_alpha
            && !crate::is_vector_footage(f)
            && self.proxy_for(item).is_none()
            && !layer.switches.collapse
            && layer.track_matte.is_none()
            && layer.masks().is_none_or(|m| m.children.is_empty())
            && !self.blurred(ctx, layer)
            && self.drawn_plainly(ctx, layer)
            && self.spans_canvas(ctx, layer, size, exact)
    }

    /// Draw the topmost precomp that may hide all below it, for an export frame on the CPU. Only its
    /// pixels tell whether it does ([`PrecompCover::opaque`]). Whoever leaves the layers below out
    /// calls [`Self::read_hidden`] for them.
    pub(crate) fn draw_precomp_cover<'l>(&self, ctx: &EvalCtx, visible: &[&'l Layer], size: (u32, u32)) -> Option<PrecompCover<'l>> {
        if !self.precomp_cover
            || self.job.is_none()
            || self.opts.backend != crate::Backend::Cpu
            || self.active_accel().is_some()
            || !self.top
            || self.depth != 0
            || self.clip.is_some()
            || self.part.is_some()
            || self.opacity_mul != 1.0
            // Rounded, a colour below an opaque one leaves no trace. Unrounded, it need not be finite.
            || self.pipe.levels.is_none()
            || self.pipe.to_blend().is_some()
            || self.vector_failure.is_some_and(|failure| failure.get().is_some())
        {
            return None;
        }
        let hidden = self.topmost_cover(ctx, visible, |_, l| self.precomp_may_hide(ctx, l, size));
        // Footage higher up is cheaper to try, and hides this precomp too.
        if hidden == 0 || self.covered_by_footage(ctx, visible, size, false) > hidden {
            return None;
        }
        let layer = visible[hidden];
        let styled = self.styled(ctx, layer, None)?;
        // A picture that is short of something it needs is not evidence.
        let whole = !self.footage.called_off() && self.vector_failure.is_none_or(|failure| failure.get().is_none());
        let opaque = whole && self.fills_opaquely(ctx, layer, &styled.body, size);
        log::trace!(target: "effectcraft_cover", "cpu_precomp_cover job={:?} comp={} tick={} hidden={} outcome={}",
            self.job, ctx.comp_id.0, ctx.time.0, if opaque { hidden } else { 0 }, if opaque { "opaque" } else { "not_opaque" });
        Some(PrecompCover { layer, hidden, opaque, body: styled.body, key: styled.key })
    }

    /// Draw the layer of `cover` in its turn, with the picture that is there already.
    pub(crate) fn place_precomp_cover(&self, ctx: &EvalCtx, cover: &PrecompCover, canvas: &mut Canvas, blank: bool) -> Region {
        self.draw_plain(ctx, cover.layer, (&cover.body, cover.key), canvas, 1.0, blank)
    }

    /// Could the picture of precomp `layer`, once drawn, hide the canvas? It must also come out the
    /// same drawn before the layers below it: no expression or plug-in in it, which may keep state.
    fn precomp_may_hide(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> bool {
        let LayerSource::Comp { item } = layer.source else { return false };
        let plugin = |effect: &str| !effectcraft_effects::registry().iter().any(|spec| spec.id == effect);
        let runs_plugin = |l: &Layer| l.effects().is_some_and(|fx| fx.groups().any(|g| matches!(&g.kind, GroupKind::Effect { effect } if plugin(effect))));
        self.proxy_for(item).is_none()
            && !layer.switches.collapse
            && layer.track_matte.is_none()
            && layer.masks().is_none_or(|m| m.children.is_empty())
            && layer.layer_styles().is_none()
            && self.independent_2d(ctx, layer)
            && !self.blurred(ctx, layer)
            && self.drawn_plainly(ctx, layer)
            && self.layer_opacity(ctx, layer) == 1.0
            && self.spans_canvas(ctx, layer, size, false)
            && !self.any_inside(item, |l| l.props.any_prop(&mut |p| p.has_expression()) || runs_plugin(l))
    }

    /// Does each pixel of the canvas get exactly one pixel of `body`, and an opaque one?
    fn fills_opaquely(&self, ctx: &EvalCtx, layer: &Layer, body: &Buf, (width, height): (u32, u32)) -> bool {
        let m = self.window_matrix(ctx, layer, SourceWindow::of(body));
        if !m.is_affine() || !super::whole_pixel_shift(&m) {
            return false;
        }
        let img = &body.img;
        let (x, y) = (-m.0[0][2], -m.0[1][2]);
        let inside = |start: f64, len: u32, limit: u32| len > 0 && start >= 0.0 && start + f64::from(len) <= f64::from(limit);
        if !inside(x, width, img.width) || !inside(y, height, img.height) {
            return false;
        }
        let (x, y, stride) = (x as usize, y as usize, img.width as usize);
        img.data[y * stride..(y + height as usize) * stride]
            .par_chunks(stride)
            .all(|row| row[x..x + width as usize].iter().all(|p| p[3] == 1.0 && p.iter().all(|v| v.is_finite())))
    }

    /// Does the layer's rectangle reach over the whole canvas, with room for what is sampled around
    /// each pixel?
    fn spans_canvas(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32), exact: bool) -> bool {
        let (w, h) = ctx.source_size(layer);
        let m = self.window_matrix(ctx, layer, SourceWindow { size: [w, h], offset: [0.0; 2], scale: 1.0 });
        let Some(back) = m.is_affine().then(|| m.inverse()).flatten() else { return false };
        let k = &m.0;
        let straight = k[0][1] == 0.0 && k[1][0] == 0.0 && k[0][0] > 0.0 && k[1][1] > 0.0;
        let as_is = straight && k[0][0] == 1.0 && k[1][1] == 1.0 && k[0][2].fract() == 0.0 && k[1][2].fract() == 0.0;
        if !as_is && self.pipe.levels.is_none() {
            // Resampled alpha may come out a rounding error below one, which stays without levels.
            return false;
        }
        // Bilinear samples of a reduced picture stay inside it up to its edge.
        let reduced = straight && k[0][0] <= 1.0 && k[1][1] <= 1.0 && self.sampling(layer) != Sampling::Bicubic;
        let room = if as_is || reduced && !exact { 0.0 } else { 2.0 };
        let (cw, ch) = (f64::from(size.0), f64::from(size.1));
        bounds([(0.0, 0.0), (cw, 0.0), (0.0, ch), (cw, ch)].map(|(x, y)| back.apply(vec2(x, y)))).is_some_and(|[x0, y0, x1, y1]| {
            let inside = |lo: f64, hi: f64, len: u32| lo >= room - 1e-6 && hi <= f64::from(len) - room + 1e-6;
            inside(x0, x1, w) && inside(y0, y1, h)
        })
    }

    /// Is `layer` drawn in full strength over what is below it, with nothing of its own but its picture?
    fn drawn_plainly(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        !layer.switches.adjustment
            && !layer.is_3d()
            && layer.blend_mode == BlendMode::Normal
            && !layer.preserve_transparency
            && !has_effects(layer)
            && self.quality(layer) != Quality::Wireframe
            && settled(ctx, layer)
            && !styles::active(ctx, layer)
            && self.layer_opacity(ctx, layer) >= 1.0
    }

    /// Is the solid as large as the canvas at all? Most are not, and need no closer look.
    fn could_span(&self, ctx: &EvalCtx, layer: &Layer, (width, height): (u32, u32)) -> bool {
        let (w, h) = ctx.source_size(layer);
        let spans = |solid: u32, canvas: u32| f64::from(solid) * self.opts.scale + 1.0 >= f64::from(canvas);
        spans(w, width) && spans(h, height)
    }

    /// Does `layer` show footage that a strict export must read?
    fn reads_footage(&self, layer: &Layer) -> bool {
        match layer.source {
            LayerSource::Footage { item } => self.fails_unread(item),
            LayerSource::Comp { item } => self.must_read(item),
            _ => false,
        }
    }

    /// Could drawing `layer` read footage other than its own ([`Self::read_hidden`] reads that)?
    fn may_need_footage(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        matches!(layer.source, LayerSource::Comp { .. }) && self.reads_footage(layer)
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
                // Opt-in pointwise rect-culling: these paint nothing outside the painted
                // rectangle, so they spread 0 (same gate as the cover decision).
                _ if effectcraft_effects::rect_cull_pointwise_enabled() && spec.pointwise_preserves_transparency(&params) => 0.0,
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
            || !settled(ctx, layer)
            || styles::active(ctx, layer)
            || self.vector_failure.is_some() && self.track_matte(ctx, layer).is_some_and(|(m, _)| self.reads_footage(m))
        {
            return false;
        }
        let Some(painted) = self.painted(ctx, layer) else { return false };
        // Damage and fixed crops already require a pixel-local backdrop.
        // Compare the complete painted extent (including effect spread) with
        // the requested output, never with a clip inherited by a child comp.
        let [left, top, right, bottom] = match self.clip {
            Some(r) if self.depth == 0 && self.top && r.within(size.0, size.1) => [r.x0, r.y0, r.x1, r.y1],
            _ => [0, 0, size.0, size.1],
        }
        .map(f64::from);
        let [w, h] = painted.size.map(f64::from);
        let outside = |samples: usize| {
            let at = self.placement_at(ctx, layer, painted, samples);
            let corners = at.matrices.iter().flat_map(|m| [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| m.apply(vec2(x, y))));
            bounds(corners).is_some_and(|[x0, y0, x1, y1]| x1 < left - SLACK || y1 < top - SLACK || x0 > right + SLACK || y0 > bottom + SLACK)
        };
        // One in sight at the frame's own time is drawn, without a look at the rest of its shutter.
        outside(1) && (!self.blurred(ctx, layer) || outside(self.mb_samples(ctx, layer, painted))) && !self.evaluates(ctx, layer)
    }

    /// The most `layer` paints before it is placed.
    fn painted(&self, ctx: &EvalCtx, layer: &Layer) -> Option<SourceWindow> {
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
        known.then_some(SourceWindow { size: [w as u32, h as u32], offset: [around - x0, around - y0], scale: 1.0 })
    }
}
