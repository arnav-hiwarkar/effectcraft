//! Keep the placed coverage of an independent adjustment solid across frames of a CPU job.
//! The white source, masks and placement read no backdrop. Effects and the final mix do.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use effectcraft_project::{ItemId, ItemKind, Layer, LayerSource, Node, PropGroup};
use effectcraft_raster::Sampling;

use super::{Inner, LayerCache};
use crate::layers::Coverage;
use crate::memory::{Accountant, Candidate};
use crate::reads::ReadLog;
use crate::{Backend, EvalCtx, Renderer};

const MAX_MATTES: usize = 4;
const MAX_BYTES: usize = 128 << 20;

/// Inputs outside the immutable layer. The adjustment source is white regardless of
/// the solid's colour. Its native size and pixel aspect still affect the warp.
#[derive(PartialEq)]
struct Inputs {
    job: u64,
    comp: ItemId,
    renderer: effectcraft_project::Renderer,
    comp_aspect: u64,
    solid: (u32, u32, u64),
    size: (u32, u32),
    scale: u64,
    sampling: Sampling,
    pipe: u64,
    provider: Option<Provider>,
}

/// A provider has its own lifetime and solid item. Luma can change when
/// only the item's colour changes, without editing either layer.
struct Provider {
    layer: Weak<Layer>,
    solid: (u32, u32, u64),
    color: [u32; 3],
    sampling: Sampling,
}

impl PartialEq for Provider {
    fn eq(&self, other: &Self) -> bool {
        self.layer.ptr_eq(&other.layer) && self.solid == other.solid && self.color == other.color && self.sampling == other.sampling
    }
}

pub(super) struct Prepared {
    inputs: Inputs,
    // Holding a Weak keeps the address unique. Arc::make_mut copies the layer or
    // dissociates this Weak even when no undo snapshot survives the edit.
    layer: Weak<Layer>,
    image: Arc<Coverage>,
    cost: Candidate,
}

impl Prepared {
    fn matches(&self, inputs: &Inputs, layer: &Layer) -> bool {
        self.inputs == *inputs && std::ptr::eq(self.layer.as_ptr(), layer)
    }

    pub(super) fn candidate(&self) -> Option<Candidate> {
        (Arc::strong_count(&self.image) == 1).then_some(self.cost)
    }
}

impl Inner {
    fn room_for_matte(&self, bytes: usize) -> bool {
        let held: usize = self.mattes.iter().map(|m| m.cost.bytes).sum();
        self.mattes.len() < MAX_MATTES && held.saturating_add(bytes) <= MAX_BYTES.min(self.budget / 4) && bytes <= self.budget.saturating_sub(self.bytes)
    }

    pub(super) fn drop_matte(&mut self, i: usize) -> usize {
        let bytes = self.mattes.swap_remove(i).cost.bytes;
        self.bytes -= bytes;
        bytes
    }

    pub(super) fn forget_mattes(&mut self) {
        for m in self.mattes.drain(..) {
            self.bytes -= m.cost.bytes;
        }
    }
}

enum Plan {
    Ready(Arc<Coverage>),
    Prepare(Inputs, Weak<Layer>),
}

/// The adjustment's opacity is mixed after coverage. A provider's opacity
/// is baked into its pixels. Neither placement nor a mask may read a clock.
fn invariant(layer: &Layer, adjustment: bool) -> bool {
    let flat = |g: &PropGroup, transform: bool| {
        g.children.len() <= 32
            && g.children.iter().all(|n| {
                let Node::Prop(p) = n else { return false };
                p.expr.is_none() && (p.keys.is_empty() || (adjustment && transform && p.match_id == "opacity"))
            })
    };
    layer.props.children.len() <= 32
        && layer.transform().is_some_and(|g| flat(g, true))
        && layer.masks().is_some_and(|m| m.children.len() <= 32 && m.children.iter().all(|n| matches!(n, Node::Group(g) if flat(g, false))))
}

impl Renderer<'_> {
    fn matte_available(&self, cache: &LayerCache) -> bool {
        self.cache_to_keep().is_some() && !cache.gated() && !self.partial.is_some_and(|p| p.load(Ordering::Relaxed))
    }

    fn fixed_provider(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Provider> {
        let track = layer.track_matte?;
        let provider = ctx.comp.layers.as_arcs().iter().take(256).find(|l| l.id == track.layer)?;
        let LayerSource::Solid { item } = provider.source else { return None };
        // Visibility as a layer does not control a matte read. Recheck the
        // in/out points even for a cache hit, before looking up the pixels.
        if provider.id == layer.id
            || !provider.is_active_at(ctx.time)
            || provider.switches.adjustment
            || provider.switches.collapse
            || provider.track_matte.is_some()
            || provider.layer_styles().is_some()
            || provider.effects().is_some_and(|fx| !fx.children.is_empty())
            || !self.independent_2d(ctx, provider)
            || !invariant(provider, false)
        {
            return None;
        }
        let source = self.project.item(item)?;
        let ItemKind::Solid(s) = &source.kind else { return None };
        source.proxy.is_none().then(|| Provider {
            layer: Arc::downgrade(provider),
            solid: (s.width, s.height, s.pixel_aspect.to_bits()),
            color: s.color.map(f32::to_bits),
            sampling: self.sampling(provider),
        })
    }

    fn matte_plan(&self, cache: &LayerCache, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Option<Plan> {
        let job = self.job?;
        let LayerSource::Solid { item } = layer.source else { return None };
        if !layer.switches.adjustment
            || layer.switches.collapse
            || self.opts.backend != Backend::Cpu
            || self.opts.roi.is_some()
            || self.clip.is_some()
            || self.part.is_some()
            || self.depth != 0
            || !self.independent_2d(ctx, layer)
            || !self.single_placement(ctx, layer)
            || !self.matte_available(cache)
        {
            return None;
        }
        let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
        let inputs = Inputs {
            job,
            comp: ctx.comp_id,
            renderer: ctx.comp.renderer,
            comp_aspect: ctx.comp.pixel_aspect.to_bits(),
            solid: (s.width, s.height, s.pixel_aspect.to_bits()),
            size,
            scale: self.opts.scale.to_bits(),
            sampling: self.sampling(layer),
            pipe: self.pipe.key(),
            provider: if layer.track_matte.is_some() { Some(self.fixed_provider(ctx, layer)?) } else { None },
        };
        {
            let mut g = cache.inner.lock().ok()?;
            if let Some(m) = g.mattes.iter_mut().find(|m| m.matches(&inputs, layer)) {
                m.cost.used = crate::memory::tick();
                return Some(Plan::Ready(m.image.clone()));
            }
            // (only what the layer covers is kept: how much is known once it is drawn)
            if !g.room_for_matte(0) {
                return None;
            }
        }
        if !invariant(layer, true) {
            return None;
        }
        let owner = ctx.comp.layers.as_arcs().iter().take(256).find(|l| std::ptr::eq(Arc::as_ptr(l), layer))?;
        Some(Plan::Prepare(inputs, Arc::downgrade(owner)))
    }

    pub(crate) fn adjustment_matte(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Option<Arc<Coverage>> {
        let ordinary = || self.make_adjustment_matte(ctx, layer, size).map(Arc::new);
        let Some(cache) = self.cache else { return ordinary() };
        let (inputs, owner) = match self.matte_plan(cache, ctx, layer, size) {
            Some(Plan::Ready(matte)) => return Some(matte),
            Some(Plan::Prepare(inputs, owner)) => (inputs, owner),
            None => return ordinary(),
        };

        // Run the actual draw outside the lock. A future source or mask change
        // that introduces a file read must fall back even on a complete read.
        let started = web_time::Instant::now();
        let log = ReadLog::new();
        let r = Renderer { reads: Some(&log), ..*self };
        let result = r.make_adjustment_matte(&r.with_reads(ctx), layer, size);
        let reads = log.into_files();
        if let Some(frame) = self.reads {
            frame.note_all(&reads);
        }
        let image = Arc::new(result?);
        if !reads.is_empty() || !reads.is_complete() || reads.is_unkeyed() || reads.is_partial() || !self.matte_available(cache) {
            return Some(image);
        }
        let bytes = image.image.data.capacity().saturating_mul(size_of::<effectcraft_raster::Px>());
        let cost_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX).max(1);
        {
            let Ok(mut g) = cache.inner.lock() else { return Some(image) };
            // Parallel frames may have completed the same preparation meanwhile.
            if let Some(m) = g.mattes.iter().find(|m| m.matches(&inputs, layer)) {
                return Some(m.image.clone());
            }
            if !g.room_for_matte(bytes) {
                return Some(image);
            }
            let cost = Candidate::new(crate::memory::tick(), bytes, cost_us);
            g.mattes.push(Prepared { inputs, layer: owner, image: image.clone(), cost });
            g.bytes += bytes;
        }
        Accountant::global().note_growth(bytes);
        Some(image)
    }
}

#[cfg(test)]
mod tests;
