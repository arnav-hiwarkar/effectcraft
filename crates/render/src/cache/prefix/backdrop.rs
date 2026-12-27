//! A static adjustment consumes the composite below it. Its output can
//! survive a moving foreground even when no two complete frames match.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use effectcraft_effects::Buf;
use effectcraft_keyframe::Value;
use effectcraft_project::{Comp, GroupKind, ItemId, ItemKind, Layer, LayerSource, Quality, Solid};
use effectcraft_time::Tick;

use super::{Artifact, EffectPlan, Trim, cost_driver, properties, time_dependent};
use crate::cache::{CachedPixels, KeyHasher, KeyState, hash_debug, pointwise};
use crate::canvas::Canvas;
use crate::{EvalCtx, Renderer};

pub(super) struct Backdrop {
    artifact: Artifact,
    bytes: usize,
    layers: Vec<(Weak<Layer>, Option<Solid>)>,
    ends_in_grades: bool,
}

/// At most one cut can spend the unused part of the first batch's budget.
/// No per-frame entries and no waiting for another batch to finish.
pub(super) struct Additional {
    common: Trim,
    inserts: Vec<Trim>,
    room: usize,
    window: Duration,
    guides: bool,
    started: AtomicBool,
    backdrop: OnceLock<Backdrop>,
}

impl Renderer<'_> {
    pub(super) fn reserve_backdrop(&self, ctx: &EvalCtx, primary: &Backdrop, visible: &[&Layer], room: usize, window: Duration) -> Additional {
        let mut common = Tick(i64::MIN)..Tick(i64::MAX);
        for layer in visible.iter().take(primary.layers.len()) {
            common.start = common.start.max(layer.in_point);
            common.end = common.end.min(layer.out_point);
        }
        // A card can enter below the adjustment without any held layer
        // leaving. Only generated inserts can themselves extend the proof.
        // An inactive solo layer still participates in the switch policy.
        let mut inserts = Vec::new();
        let solo = ctx.comp.any_solo();
        for layer in ctx.comp.layers.iter().rev() {
            if primary.layers.last().is_some_and(|(owner, _)| std::ptr::eq(owner.as_ptr(), layer)) {
                break;
            }
            if !layer.is_active_at(ctx.time)
                && layer.in_point < layer.out_point
                && self.includes_video(layer, solo)
                && matches!(layer.source, LayerSource::Solid { .. } | LayerSource::Text | LayerSource::Shape)
            {
                inserts.push(layer.in_point..layer.out_point);
            }
        }
        Additional { common, inserts, room, window, guides: self.opts.guides, started: AtomicBool::new(false), backdrop: OnceLock::new() }
    }
}

enum Adjustment {
    Other,
    Spatial,
    Grades(usize),
}

fn adjustment(layer: &Layer) -> Option<Adjustment> {
    let Some(fx) = layer.effects() else { return Some(Adjustment::Other) };
    if fx.children.len() > 16 || fx.props().next().is_some() {
        return None;
    }
    let mut costly = false;
    for g in fx.groups() {
        let GroupKind::Effect { effect } = &g.kind else { return None };
        if !g.enabled {
            return None;
        }
        if let Some(driver) = cost_driver(effect)? {
            costly |= matches!(g.get(driver)?.value, Value::Scalar(v) if v.is_finite() && v >= 1.0);
        }
    }
    Some(if !layer.switches.adjustment || !layer.switches.effects || fx.children.is_empty() {
        Adjustment::Other
    } else if pointwise(layer) {
        Adjustment::Grades(fx.children.len())
    } else if costly {
        Adjustment::Spatial
    } else {
        Adjustment::Other
    })
}

impl Renderer<'_> {
    fn backdrop_layer(&self, ctx: &EvalCtx, layer: &Layer, room: usize) -> Option<Adjustment> {
        if !self.independent_2d(ctx, layer)
            || self.quality(layer) == Quality::Wireframe
            || layer.switches.motion_blur
            || layer.switches.collapse
            || layer.track_matte.is_some()
            || layer.layer_styles().is_some()
            || properties(&layer.props, 0, &mut 512)?
            || time_dependent(layer, true)
        {
            return None;
        }
        match layer.source {
            LayerSource::Solid { item } => {
                let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
                let (w, h) = crate::frame_size(s.width, s.height, self.opts.scale);
                if (w as usize).checked_mul(h as usize)?.checked_mul(size_of::<effectcraft_raster::Px>())? > room {
                    return None;
                }
            }
            LayerSource::Shape if !layer.switches.adjustment => {}
            LayerSource::Text if !layer.switches.adjustment && crate::text::plain_bundled_text(ctx, layer) => {}
            _ => return None,
        }
        adjustment(layer)
    }

    fn backdrop_context(&self) -> bool {
        self.top && self.inherited.is_none() && self.opacity_mul == 1.0 && !self.whole_raster && self.collapse3d.is_none()
    }

    pub(super) fn backdrop_end(&self, ctx: &EvalCtx, next: &EvalCtx, visible: &[&Layer], room: usize) -> Option<usize> {
        if !self.backdrop_context() || !visible.iter().any(|l| l.switches.adjustment) {
            return None;
        }
        let mut end = None;
        let mut artwork = false;
        let mut grades = 0;
        let next_visible = self.visible_layers(next);
        // A completely held picture already has a cheaper path. Leave at least
        // one layer live, and require the same bottom stack on both demands.
        for (i, (&layer, &other)) in visible.iter().zip(&next_visible).take(16).enumerate() {
            if i + 1 == visible.len() || !std::ptr::eq(layer, other) {
                break;
            }
            let Some(kind) = self.backdrop_layer(ctx, layer, room) else { break };
            let paints = ctx.opacity(layer) > 0.0;
            match kind {
                Adjustment::Grades(count) if artwork && paints => {
                    // Pointwise passes flush pending warps and round each layer.
                    // Require two stages as a cost heuristic, and a complete
                    // run on both demands so layer fusion stays unchanged.
                    grades += count;
                    if grades >= 2
                        && !visible[i + 1].switches.adjustment
                        && next_visible.get(i + 1).is_some_and(|l| !l.switches.adjustment)
                    {
                        end = Some(i + 1);
                    }
                }
                _ => {
                    grades = 0;
                    if matches!(kind, Adjustment::Spatial) && artwork && paints {
                        end = Some(i + 1);
                    }
                }
            }
            artwork |= !layer.switches.adjustment && paints;
        }
        end
    }

    pub(super) fn prepare_backdrop(&self, ctx: &EvalCtx, snapshot: &Arc<Comp>, visible: &[&Layer], room: &mut usize) -> Option<Backdrop> {
        let mut layers = Vec::with_capacity(visible.len());
        let mut h = KeyHasher::start();
        hash_debug(
            &mut h,
            &("adjusted-background-v1", self.job?, ctx.comp_id, snapshot.width, snapshot.height, snapshot.pixel_aspect, self.pipe.key(), self.opts),
        );
        for &layer in visible {
            let owner = snapshot.layers.as_arcs().iter().find(|l| std::ptr::eq(Arc::as_ptr(l), layer))?;
            let solid = if let LayerSource::Solid { item } = layer.source {
                let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
                Some(s.clone())
            } else {
                None
            };
            hash_debug(&mut h, &(layer, &solid));
            layers.push((Arc::downgrade(owner), solid));
        }
        let (w, height) = crate::frame_size(snapshot.width, snapshot.height, self.opts.scale);
        let before = *room;
        let artifact = self.make_artifact(ctx, snapshot, h.key(), room, true, |r| {
            let mut canvas = Canvas::new(w, height);
            r.draw_visible(&r.with_reads(ctx), &mut canvas, visible, true, true);
            Some(Arc::new(Buf { img: canvas.finish(), offset: [0.0; 2], scale: r.opts.scale }))
        })?;
        Some(Backdrop { artifact, bytes: before - *room, layers, ends_in_grades: pointwise(visible.last()?) })
    }

    pub(super) fn prepare_additional(&self, plan: &EffectPlan, comp: ItemId, times: &[Tick]) {
        let Some(slot) = plan.additional.get() else { return };
        if slot.started.load(Ordering::Relaxed) || slot.guides != self.opts.guides {
            return;
        }
        // Probe actual demands only, with at most one span per stack position.
        // These spans predict demand. Hits revalidate the live bottom stack.
        let Some(pair) = times.windows(2).take(32).find(|pair| {
            let (a, b) = (&pair[0], &pair[1]);
            a != b && ((!slot.common.contains(a) && !slot.common.contains(b)) || slot.inserts.iter().any(|span| span.contains(a) && span.contains(b)))
        }) else { return };
        let started = web_time::Instant::now();
        let (Some(primary), Some(cache), Some(ctx)) = (plan.backdrop.get(), self.cache, self.eval_ctx(comp, pair[0])) else { return };
        if !self.backdrop_context() || self.artifact(&ctx, &primary.artifact, false).is_none() || slot.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let Some(snapshot) = primary.artifact.snapshot.upgrade() else { return };
        let budget = cache.budget();
        let mut room = slot.room.min((budget / 4).saturating_sub(primary.bytes)).min(budget.saturating_sub(cache.stats().bytes));
        let size = crate::frame_size(snapshot.width, snapshot.height, self.opts.scale);
        let estimate = (size.0 as usize).saturating_mul(size.1 as usize).saturating_mul(size_of::<effectcraft_raster::Px>());
        if room < estimate {
            return;
        }
        let visible = self.visible_layers(&ctx);
        let Some(end) = self.backdrop_end(&ctx, &ctx.at(pair[1]), &visible, room) else { return };
        if end > self.covered_below(&ctx, &visible, size)
            && started.elapsed() < slot.window
            && self.prefix_available()
            && let Some(background) = self.prepare_backdrop(&ctx, &snapshot, &visible[..end], &mut room)
        {
            let _ = slot.backdrop.set(background);
        }
    }

    /// Equal prefix lengths across a cut say nothing about the pictures.
    /// Compare the selected slots without materializing either canvas.
    pub(crate) fn shared_backdrop_end(&self, now: &EvalCtx, then: &EvalCtx, above: &[&Layer], below: &[&Layer]) -> Option<usize> {
        let (a, CachedPixels::Backdrop(_)) = self.backdrop_pixels(now, above)? else { return None };
        let (b, _) = self.backdrop_pixels(then, below)?;
        std::ptr::eq(a, b).then_some(a.layers.len())
    }

    fn backdrop_pixels(&self, ctx: &EvalCtx, visible: &[&Layer]) -> Option<(&Backdrop, CachedPixels)> {
        let plan = self.effect_plan?;
        let primary = plan.backdrop.get()?;
        if !self.backdrop_context() {
            return None;
        }
        self.match_backdrop(ctx, visible, primary).map(|px| (primary, px)).or_else(|| {
            let other = plan.additional.get()?.backdrop.get()?;
            self.match_backdrop(ctx, visible, other).map(|px| (other, px))
        })
    }

    fn match_backdrop(&self, ctx: &EvalCtx, visible: &[&Layer], p: &Backdrop) -> Option<CachedPixels> {
        // In/out points can introduce a different layer anywhere in the prefix
        // even when the composition allocation and every property are unchanged.
        let n = p.layers.len();
        // A trim just above an otherwise identical prefix can extend the
        // renderer's fused adjustment run. Rebuild that run together.
        if p.ends_in_grades && visible.get(n).is_some_and(|l| l.switches.adjustment) {
            return None;
        }
        for (&layer, (owner, solid)) in visible.get(..n)?.iter().zip(&p.layers) {
            if !std::ptr::eq(owner.as_ptr(), layer) || !self.independent_2d(ctx, layer) {
                return None;
            }
            if let LayerSource::Solid { item } = layer.source {
                let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
                if solid.as_ref() != Some(s) {
                    return None;
                }
            }
        }
        self.artifact(ctx, &p.artifact, true)
    }

    pub(crate) fn planned_backdrop(&self, ctx: &EvalCtx, visible: &[&Layer]) -> Option<(Canvas, usize)> {
        let (p, pixels) = self.backdrop_pixels(ctx, visible)?;
        let canvas = match pixels {
            CachedPixels::Glyph(_) => return None,
            CachedPixels::Layer(buf) => Canvas::of(Arc::unwrap_or_clone(buf).img),
            CachedPixels::Backdrop(px) => {
                let (w, h) = crate::frame_size(ctx.comp.width, ctx.comp.height, self.opts.scale);
                Canvas::shared(w, h, px)?
            }
        };
        Some((canvas, p.layers.len()))
    }
}
