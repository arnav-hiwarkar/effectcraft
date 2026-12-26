//! A spatial adjustment consumes the entire composite below it. Its output can
//! survive a moving foreground even when no two complete frames match.

use std::sync::{Arc, Weak};

use effectcraft_effects::Buf;
use effectcraft_keyframe::Value;
use effectcraft_project::{Comp, GroupKind, ItemKind, Layer, LayerSource, Quality, Solid};

use super::{Artifact, cost_driver, properties, time_dependent};
use crate::cache::{CachedPixels, KeyHasher, KeyState, hash_debug, pointwise};
use crate::canvas::Canvas;
use crate::{EvalCtx, Renderer};

pub(super) struct Backdrop {
    artifact: Artifact,
    layers: Vec<(Weak<Layer>, Option<Solid>)>,
}

// An adjustment at the end must flush deferred warps and finish its own
// quantisation. Never cut through a run of pointwise layers.
fn spatial(layer: &Layer) -> Option<bool> {
    let Some(fx) = layer.effects() else { return Some(false) };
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
    Some(costly && layer.switches.adjustment && layer.switches.effects && !pointwise(layer))
}

impl super::EffectPlan {
    /// Cheap job admission before sampling visibility. The full planner still
    /// proves both demands, all inputs, and the cache budget before drawing.
    pub fn backdrop_candidate(comp: &Comp) -> bool {
        comp.layers.iter().enumerate().any(|(i, l)| {
            i > 0
                && i + 1 < comp.layers.len()
                && l.switches.adjustment
                && !l.switches.motion_blur
                && spatial(l) == Some(true)
                && properties(&l.props, 0, &mut 512) == Some(false)
        })
    }
}

impl Renderer<'_> {
    fn backdrop_layer(&self, ctx: &EvalCtx, layer: &Layer, room: usize) -> Option<bool> {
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
        spatial(layer)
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
        // A completely held picture already has a cheaper path. Leave at least
        // one layer live, and require the same bottom stack on both demands.
        for (i, (layer, other)) in visible.iter().zip(self.visible_layers(next)).take(16).enumerate() {
            if i + 1 == visible.len() || !std::ptr::eq(*layer, other) {
                break;
            }
            let Some(spatial) = self.backdrop_layer(ctx, layer, room) else { break };
            if spatial && artwork && ctx.opacity(layer) > 0.0 {
                end = Some(i + 1);
            }
            artwork |= !layer.switches.adjustment && ctx.opacity(layer) > 0.0;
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
        let artifact = self.make_artifact(ctx, snapshot, h.key(), room, true, |r| {
            let mut canvas = Canvas::new(w, height);
            r.draw_visible(&r.with_reads(ctx), &mut canvas, visible, true, true);
            Some(Arc::new(Buf { img: canvas.finish(), offset: [0.0; 2], scale: r.opts.scale }))
        })?;
        Some(Backdrop { artifact, layers })
    }

    /// Check the same immutable artifact at both times without making either
    /// canvas writable. In particular a deep backdrop need not be cloned here.
    pub(crate) fn shared_backdrop_end(&self, now: &EvalCtx, then: &EvalCtx, above: &[&Layer], below: &[&Layer]) -> Option<usize> {
        let (_, end) = self.backdrop_pixels(now, above)?;
        self.backdrop_pixels(then, below)?;
        Some(end)
    }

    fn backdrop_pixels(&self, ctx: &EvalCtx, visible: &[&Layer]) -> Option<(CachedPixels, usize)> {
        let p = self.effect_plan?.backdrop.get()?;
        if !self.backdrop_context() {
            return None;
        }
        // In/out points can introduce a different layer anywhere in the prefix
        // even when the composition allocation and every property are unchanged.
        let n = p.layers.len();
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
        Some((self.artifact(ctx, &p.artifact)?, n))
    }

    pub(crate) fn planned_backdrop(&self, ctx: &EvalCtx, visible: &[&Layer]) -> Option<(Canvas, usize)> {
        let (pixels, n) = self.backdrop_pixels(ctx, visible)?;
        let canvas = match pixels {
            CachedPixels::Glyph(_) => return None,
            CachedPixels::Layer(buf) => {
                // A spatial adjustment above this prefix still needs the
                // exterior. Only discard it for a self-contained tile.
                if let Some(rect) = self.clip
                    && visible[n..].iter().all(|l| self.bounded(l))
                    && let Some(tile) = Canvas::backdrop_tile(&buf.img, rect)
                {
                    return Some((tile, n));
                }
                Canvas::of(Arc::unwrap_or_clone(buf).img)
            }
            CachedPixels::Backdrop(px) => {
                let (w, h) = crate::frame_size(ctx.comp.width, ctx.comp.height, self.opts.scale);
                Canvas::shared(w, h, px)?
            }
        };
        Some((canvas, n))
    }
}
