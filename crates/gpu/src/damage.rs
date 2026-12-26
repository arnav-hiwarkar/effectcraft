//! Reuse the submitted, pre-output-conversion canvas for plain 2D stacks.
//! Every input to a warp must match, including the immutable source allocation.
//! A cache miss costs work, never a guess based on time, layer ID or pixel probes.

use std::sync::{Arc, Weak};

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_project::{LayerSource, Quality};
use effectcraft_render::{EvalCtx, Renderer, styles};

use crate::context::{Enc, GpuImage, KernelImages};
use crate::ops::{WarpOptions, WarpPlan, warp_plan};

struct Draw {
    source: Weak<Buf>,
    plan: WarpPlan,
}

impl Draw {
    fn same(&self, other: &Self) -> bool {
        let (a, b) = (&self.plan.params, &other.plan.params);
        self.source.ptr_eq(&other.source)
            && self.plan.depth == other.plan.depth
            && a.u == b.u
            && a.f.iter().flatten().zip(b.f.iter().flatten()).all(|(a, b)| a.to_bits() == b.to_bits())
    }
}

pub(crate) struct Frame {
    stack: Vec<Draw>,
    image: GpuImage,
    #[cfg(test)]
    groups: usize,
}

const SIDE: u32 = 16;

/// Compare in draw order. A trim or insertion can shift an unchanged suffix.
/// Mark both footprints, including the warp's own sampling margin. Outside
/// those bounds a Normal warp just stores the already quantized backdrop.
fn dirty(size: (u32, u32), mut old: &[Draw], mut now: &[Draw]) -> Vec<f32> {
    while let (Some(a), Some(b)) = (old.last(), now.last()) {
        if !a.same(b) {
            break;
        }
        old = &old[..old.len() - 1];
        now = &now[..now.len() - 1];
    }
    if old.is_empty() && now.is_empty() {
        return Vec::new();
    }
    let cols = size.0.div_ceil(SIDE);
    let mut marked = vec![false; (cols * size.1.div_ceil(SIDE)) as usize];
    let mut origins = Vec::new();
    for i in 0..old.len().max(now.len()) {
        if let (Some(a), Some(b)) = (old.get(i), now.get(i))
            && a.same(b)
        {
            continue;
        }
        for draw in [old.get(i), now.get(i)].into_iter().flatten() {
            let [x0, y0, x1, y1] = draw.plan.params.f[4].map(|x| x as u32);
            for y in y0 / SIDE..y1.div_ceil(SIDE) {
                for x in x0 / SIDE..x1.div_ceil(SIDE) {
                    if !std::mem::replace(&mut marked[(y * cols + x) as usize], true) {
                        origins.extend([(x * SIDE) as f32, (y * SIDE) as f32]);
                    }
                }
            }
        }
    }
    origins
}

/// Only replace the plain styled-buffer branch of the walk. The finished
/// body includes masks and working-space conversion. Keep sources alive
/// during planning only, subject to the existing upload budget.
fn prepare<'a>(r: &Renderer<'a>, ctx: &EvalCtx<'a>, size: (u32, u32), mut budget: usize) -> Option<(Vec<Draw>, Vec<Arc<Buf>>)> {
    let layers = r.visible_layers(ctx);
    if layers.len() > 32
        || layers.iter().any(|l| {
            !matches!(l.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text)
                || l.is_3d()
                || l.switches.adjustment
                || l.blend_mode != BlendMode::Normal
                || l.preserve_transparency
                || l.track_matte.is_some()
                || r.quality(l) == Quality::Wireframe
                || (l.switches.effects && l.effects().is_some_and(|fx| !fx.children.is_empty()))
                || (r.opts.motion_blur && ctx.comp.enable_motion_blur && l.switches.motion_blur)
                || styles::active(ctx, l)
                || r.paired_effect_motion(ctx, l)
        })
    {
        return None;
    }
    let mut stack = Vec::new();
    let mut sources = Vec::new();
    for layer in layers {
        let opacity = r.layer_opacity(ctx, layer);
        if opacity <= 0.0 {
            continue;
        }
        let Some(st) = r.styled_layer(ctx, layer) else { continue };
        if !st.plain {
            return None;
        }
        let body = st.body;
        let at = r.placement(ctx, layer, &body);
        let [m] = at.matrices.as_slice() else { return None };
        let opts = WarpOptions { sampling: at.sampling, mode: layer.blend_mode, opacity, seed: at.seed };
        let Some(plan) = warp_plan(size, (body.img.width, body.img.height), m, opts, None, r.pipe().levels) else { continue };
        budget = budget.checked_sub(std::mem::size_of_val(body.img.data.as_slice()))?;
        stack.push(Draw { source: Arc::downgrade(&body), plan });
        sources.push(body);
    }
    Some((stack, sources))
}

/// None declines to the ordinary walk. A failed GPU operation after admission
/// is a frame failure, just as in draw_layer.
pub(crate) fn draw<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, size: (u32, u32)) -> Option<Option<GpuImage>> {
    let cache = e.g.damage.as_ref()?;
    let (w, h) = size;
    if r.depth() != 0
        || r.opts.roi.is_some()
        || r.cache.is_none()
        || r.profile.is_some()
        || e.g.deferred.is_some()
        || u64::from(w) * u64::from(h) * 16 > 128 << 20
    {
        return None;
    }
    let (stack, sources) = prepare(r, ctx, size, e.g.upload_budget())?;
    if stack.is_empty() {
        return Some(Some(e.zeros(w, h)));
    }
    let levels = r.pipe().levels;
    let previous = cache.lock().ok()?.clone().filter(|f| (f.image.width, f.image.height) == size && f.image.levels == levels);
    let total = w.div_ceil(SIDE) * h.div_ceil(SIDE);
    let mut patch = None;
    if let Some(old) = previous {
        let origins = dirty(size, &old.stack, &stack);
        let count = (origins.len() / 2) as u32;
        if count == 0 {
            log::trace!(target: "effectcraft_gpu", "damage: held all {total} groups");
            return Some(Some(old.image.clone()));
        }
        // Pay for one full texture copy only on sparse frames. Dense frames
        // still seed the next comparison with the ordinary full warp.
        if count * 2 < total && count <= e.g.device.limits().max_compute_workgroups_per_dimension && e.g.has_kernel("warp_tiles") {
            patch = Some((old, e.data(&origins), count));
        }
    }
    let groups = patch.as_ref().map_or(total, |p| p.2);
    log::trace!(target: "effectcraft_gpu", "damage: {groups}/{total} groups per warp, {} layers", stack.len());
    let mut canvas = e.zeros(w, h);
    for (i, (draw, body)) in stack.iter().zip(sources).enumerate() {
        let Ok(()) = e.g.check_health() else { return Some(None) };
        let Some(src) = e.g.upload_buf(&body) else { return Some(None) };
        let mut reduced = Vec::new();
        let img = draw.plan.prefilter(e, &src, &mut reduced);
        let mut out = e.scratch(w, h);
        if let Some((old, data, count)) = &patch {
            // Every pass reads only the same dirty pixels of its predecessor.
            // Only the last output needs the clean pixels. Never patch a
            // submitted texture in place, even if its map hasn't finished.
            if i + 1 == stack.len() {
                e.copy_into(&old.image, &out, 0, 0);
            }
            let images = KernelImages { src: img, aux: Some(&canvas), out: &out };
            e.dispatch("warp_tiles", &draw.plan.params, images, Some(data), (*count, 1));
        } else {
            e.pixels("warp_blend", &draw.plan.params, img, Some(&canvas), &out, None);
        }
        out.levels = levels;
        canvas = out;
        e.mem_gate();
    }
    canvas.escape();
    e.damage = Some(Arc::new(Frame {
        stack,
        image: canvas.clone(),
        #[cfg(test)]
        groups: groups as usize,
    }));
    Some(Some(canvas))
}
