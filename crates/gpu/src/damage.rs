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

// One bit per admitted layer, in bottom-to-top order. Use the shader's
// clipped, inflated bounds including the sampling margin. A Normal warp
// outside these bounds only stores its already quantized backdrop.
fn coverage(size: (u32, u32), stack: &[Draw]) -> Vec<u32> {
    let cols = size.0.div_ceil(SIDE);
    let mut tiles = vec![0; (cols * size.1.div_ceil(SIDE)) as usize];
    for (i, draw) in stack.iter().enumerate() {
        let [x0, y0, x1, y1] = draw.plan.params.f[4].map(|x| x as u32);
        for y in y0 / SIDE..y1.div_ceil(SIDE) {
            for x in x0 / SIDE..x1.div_ceil(SIDE) {
                tiles[(y * cols + x) as usize] |= 1 << i;
            }
        }
    }
    tiles
}

/// Pair the first contributing draws, then the second, etc. A reorder
/// outside a tile cannot affect it. An extra draw (even a duplicate) can.
fn held(mut old: u32, mut now: u32, matches: &[u32]) -> bool {
    while old != 0 && now != 0 {
        if matches[now.trailing_zeros() as usize] & (1 << old.trailing_zeros()) == 0 {
            return false;
        }
        old &= old - 1;
        now &= now - 1;
    }
    old == now
}

fn dirty(size: (u32, u32), old: &[Draw], now: &[Draw]) -> Vec<f32> {
    if old.len() == now.len() && old.iter().zip(now).all(|(a, b)| a.same(b)) {
        return Vec::new();
    }
    // Compare immutable sources and uniform bits once per pair, never per
    // pixel. matches[i] identifies every exact counterpart in the old stack.
    let matches: Vec<u32> = now.iter().map(|draw| old.iter().enumerate().fold(0, |bits, (i, prior)| bits | (u32::from(draw.same(prior)) << i))).collect();
    let cols = size.0.div_ceil(SIDE);
    let mut origins = Vec::new();
    for (i, (a, b)) in coverage(size, old).into_iter().zip(coverage(size, now)).enumerate() {
        if !held(a, b, &matches) {
            let i = i as u32;
            origins.extend([(i % cols * SIDE) as f32, (i / cols * SIDE) as f32]);
        }
    }
    origins
}

/// Only replace the plain styled-buffer branch of the walk. The finished
/// body includes masks and working-space conversion. Keep sources alive
/// during planning only, subject to the existing upload budget.
fn prepare<'a>(r: &Renderer<'a>, ctx: &EvalCtx<'a>, size: (u32, u32), mut budget: usize) -> Option<(Vec<Draw>, Vec<Arc<Buf>>)> {
    let layers = r.visible_layers(ctx);
    if layers.len() > u32::BITS as usize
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gpu;
    use crate::tests::{Pattern, Scene, gpu, set, v3};
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::BitDepth;
    use effectcraft_render::{Accelerator, Backend, LayerCache, RenderOpts};
    use effectcraft_time::Tick;

    fn draw_at(body: &Arc<Buf>, bounds: [u32; 4], opacity: f32) -> Draw {
        let mut params = crate::context::Params::default();
        params.f[3][0] = opacity;
        params.f[4] = bounds.map(|n| n as f32);
        Draw { source: Arc::downgrade(body), plan: WarpPlan { params, depth: 0 } }
    }

    #[test]
    fn every_changed_pixel_is_covered_once_even_for_reorder_and_one_bit_changes() {
        let (a, b) = (Arc::new(Buf::default()), Arc::new(Buf::default()));
        let size = (97, 61);
        let left = [11, 14, 34, 33];
        let right = [27, 28, 97, 61];
        let old = [draw_at(&a, left, 0.5), draw_at(&b, right, 1.0)];
        let step = f32::from_bits(0.5f32.to_bits() + 1);
        for now in [
            vec![draw_at(&a, left, step), draw_at(&b, right, 1.0)],
            vec![draw_at(&b, left, 0.5), draw_at(&b, right, 1.0)],
            vec![draw_at(&b, right, 1.0), draw_at(&a, left, 0.5)],
            vec![draw_at(&b, right, 1.0)],
            vec![draw_at(&a, [96, 60, 97, 61], 0.5)],
            vec![],
        ] {
            let origins = dirty(size, &old, &now);
            assert!(!origins.is_empty());
            for y in 0..size.1 {
                for x in 0..size.0 {
                    // Independent oracle: compare the ordered inputs at every pixel.
                    let inputs = |stack: &[Draw]| {
                        stack
                            .iter()
                            .filter_map(|d| {
                                let [l, t, r, b] = d.plan.params.f[4].map(|v| v as u32);
                                (l <= x && x < r && t <= y && y < b).then_some((d.source.as_ptr(), d.plan.params.f[3][0].to_bits()))
                            })
                            .collect::<Vec<_>>()
                    };
                    let hits = origins
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .filter(|o| {
                            let (l, t) = (o[0] as u32, o[1] as u32);
                            l <= x && x < l + SIDE && t <= y && y < t + SIDE
                        })
                        .count();
                    assert!(hits <= 1 && (hits == 1 || inputs(&old) == inputs(&now)), "pixel {x},{y}");
                }
            }
        }
        assert!(dirty(size, &old, &old).is_empty());
    }

    #[test]
    fn disjoint_reordering_holds_but_duplicate_and_overlapping_draws_do_not() {
        let body = Arc::new(Buf::default());
        let left = || draw_at(&body, [0, 0, 16, 16], 0.5);
        let right = || draw_at(&body, [16, 0, 32, 16], 0.5);
        let wide = || draw_at(&body, [0, 0, 32, 16], 0.75);
        let size = (32, 16);
        let old = [left(), right(), wide()];
        assert!(dirty(size, &old, &[right(), left(), wide()]).is_empty());
        for now in [vec![right(), wide(), left()], vec![left(), left(), right(), wide()], vec![right(), wide()]] {
            assert_eq!(dirty(size, &old, &now), [0.0, 0.0], "only the left tile changed");
        }
    }

    fn scene(depth: BitDepth) -> Scene {
        let mut s = Scene::new(depth);
        let mut base = s.solid([0.21, 0.51, 0.71], 97, 61);
        set(&mut base, "transform/opacity", Value::Scalar(55.0));
        s.push(base);
        let mut card = s.solid([0.5003, 0.101, 0.904], 9, 7);
        card.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, v3(15.75, 16.25)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(96.5, 60.5))];
        card.out_point = Tick::from_seconds_f64(0.75);
        set(&mut card, "transform/opacity", Value::Scalar(63.0));
        s.push(card);
        let mut cover = s.solid([0.91, 0.25, 0.11], 11, 13);
        set(&mut cover, "transform/position", v3(14.5, 13.5));
        s.push(cover);
        s
    }

    #[test]
    fn gpu_matches_full_warp_across_seams_trims_and_abandoned_frames() {
        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        let tiled = Gpu::from_context(ctx);
        let full = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
            let s = scene(depth);
            let cache = LayerCache::new(8 << 20);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
            r.cache = Some(&cache);
            let history = || tiled.ctx.damage.as_ref().unwrap().lock().unwrap().clone().unwrap();
            let first = tiled.render(&r, s.cid, Tick::ZERO).unwrap();
            assert_eq!(first, full.render(&r, s.cid, Tick::ZERO).unwrap());
            let seed = history();
            {
                let mut e = Enc::new(&tiled.ctx);
                crate::walk::render(&mut e, &r, s.cid, Tick::from_seconds_f64(0.5)).unwrap();
                assert!(e.damage.as_ref().unwrap().groups < seed.groups);
            }
            assert!(Arc::ptr_eq(&seed, &history()), "unsubmitted image was published");
            for time in [0.5, 0.8, 0.25, 0.0] {
                let t = Tick::from_seconds_f64(time);
                let got = tiled.render(&r, s.cid, t).unwrap();
                let want = full.render(&r, s.cid, t).unwrap();
                assert!(got == want, "{depth:?} at {time}, first mismatch {:?}", got.data.iter().zip(&want.data).position(|(a, b)| a != b));
                assert!(history().groups < seed.groups, "sparse dispatch did not run");
                if time == 0.5 {
                    assert_ne!(got.data.last(), first.data.last(), "odd corner never changed");
                }
            }
            let mut hold = Enc::new(&tiled.ctx);
            let held = crate::walk::render(&mut hold, &r, s.cid, Tick::ZERO).unwrap();
            assert_eq!(hold.pending_dispatches(), 0);
            assert_eq!(hold.download(&held).unwrap(), first);
            if depth == BitDepth::Bpc32 {
                let bg = [0.2, 0.4, 0.9];
                let times = [0.5, 0.8].map(Tick::from_seconds_f64);
                let pending = times.map(|t| tiled.comp_frame_main10(&r, s.cid, t, bg).unwrap());
                for (p, t) in pending.into_iter().zip(times) {
                    let want = full.comp_frame_main10(&r, s.cid, t, bg).unwrap().finish().unwrap();
                    assert_eq!(p.finish().unwrap(), want);
                }
            }
            tiled.ctx.clear_uploads();
            assert!(tiled.ctx.damage.as_ref().unwrap().lock().unwrap().is_none());
        }
    }
}
