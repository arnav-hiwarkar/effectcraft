//! Reuse the submitted, pre-output-conversion canvas for plain 2D stacks.
//! Every input to a warp must match, including the immutable source allocation.
//! A cache miss costs work, never a guess based on time, layer ID or pixel probes.

use std::sync::{Arc, Weak};

use effectcraft_effects::Buf;
use effectcraft_project::{GroupKind, Layer, LayerSource, Quality};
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
    stack: Arc<[Draw]>,
    image: GpuImage,
    // Cumulative bounds back to a few recent canvases. The movie pool may
    // return its slots in a different order from the rendering submissions.
    changes: Vec<(Weak<Frame>, [u32; 4])>,
    #[cfg(test)]
    groups: usize,
    #[cfg(test)]
    warps: usize,
}

/// The returned movie buffer owns just this proof. No source pixels, GPU canvas
/// or texture pool lease survive through it. An allocation cannot be recycled
/// while its draw still has a Weak, even when the original Frame has gone.
pub(crate) struct Snapshot {
    frame: Weak<Frame>,
    stack: Arc<[Draw]>,
    size: (u32, u32),
    levels: Option<f32>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Change {
    Same,
    Bounds([u32; 4]),
    Unknown,
}

// Compare the two endpoints when a slot skipped intermediate canvases. With
// equal lengths, outside every changed pair's old AND new bounds the ordered
// draws contributing to a pixel are identical. A reordered stack may overdraw.
fn endpoints(old: &[Draw], now: &[Draw]) -> Change {
    if old.len() != now.len() {
        return Change::Unknown;
    }
    let mut bounds = None;
    for (a, b) in old.iter().zip(now) {
        if !a.same(b) {
            let area = |draw: &Draw| draw.plan.params.f[4].map(|v| v as u32);
            let both = union(area(a), area(b));
            bounds = Some(bounds.map_or(both, |prior| union(prior, both)));
        }
    }
    bounds.map_or(Change::Same, Change::Bounds)
}

impl Frame {
    pub(crate) fn snapshot(self: &Arc<Self>) -> Snapshot {
        Snapshot {
            frame: Arc::downgrade(self),
            stack: self.stack.clone(),
            size: (self.image.width, self.image.height),
            levels: self.image.levels,
        }
    }

    pub(crate) fn changed_since(&self, prior: &Snapshot) -> Change {
        if prior.size != (self.image.width, self.image.height) || prior.levels != self.image.levels {
            return Change::Unknown;
        }
        if std::ptr::eq(prior.frame.as_ptr(), self) {
            return Change::Same;
        }
        // Most slots are one frame behind. The compositor already did this comparison.
        if let Some((frame, rect)) = self.changes.first()
            && frame.ptr_eq(&prior.frame)
        {
            return Change::Bounds(*rect);
        }
        // A card can move far and then almost back. Prefer the endpoint bounds
        // when contained in the history. Keep tile history for stack edits.
        let history = self.changes.iter().find(|(frame, _)| frame.ptr_eq(&prior.frame));
        match (endpoints(&prior.stack, &self.stack), history) {
            (direct, None) => direct,
            (Change::Same, _) => Change::Same,
            (Change::Bounds(rect), Some((_, old))) if union(rect, *old) == *old => Change::Bounds(rect),
            (_, Some((_, old))) => Change::Bounds(*old),
        }
    }

    /// A single replaced draw can leave two distant islands. Compare with
    /// the actual returned movie slot, even if other canvases intervened.
    /// Everywhere outside both landings the ordered inputs are unchanged.
    pub(crate) fn separate_landings(&self, prior: &Snapshot) -> Option<[[u32; 4]; 2]> {
        if prior.size != (self.image.width, self.image.height) || prior.levels != self.image.levels || prior.stack.len() != self.stack.len() {
            return None;
        }
        let mut changes = prior.stack.iter().zip(self.stack.iter()).filter(|(a, b)| !a.same(b));
        let (old, new) = changes.next()?;
        if changes.next().is_some() {
            return None;
        }
        Some([old, new].map(|draw| draw.plan.params.f[4].map(|v| v as u32)))
    }

    // Half-open pixel bounds. Only a sparse copy establishes ancestry.
    // A full redraw breaks the chain, even if some layers matched.
    fn changes_from(old: &Arc<Self>, ids: &[usize], cols: u32) -> Vec<(Weak<Self>, [u32; 4])> {
        let mut bounds = [u32::MAX, u32::MAX, 0, 0];
        for &id in ids {
            let (x, y) = (id as u32 % cols * SIDE, id as u32 / cols * SIDE);
            bounds = union(bounds, [x, y, x + SIDE, y + SIDE]);
        }
        let mut changes = vec![(Arc::downgrade(old), bounds)];
        changes.extend(old.changes.iter().take(2).map(|(frame, rect)| (frame.clone(), union(bounds, *rect))));
        changes
    }

    /// A packer can reuse our proof only if it consumes the very same
    /// texture. Colour transforms and HDR readback replace that texture.
    /// A different worker may already have displaced a hold from history.
    pub(crate) fn for_canvas(e: &Enc, canvas: &GpuImage) -> Option<Arc<Self>> {
        let frame = match &e.damage {
            Some(pending) => Arc::clone(pending),
            None => e.g.damage.as_ref()?.lock().ok()?.clone()?,
        };
        (frame.image.texture == canvas.texture).then_some(frame)
    }
}

fn union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

const SIDE: u32 = 16;

// One bit per admitted layer, in bottom-to-top order. Use the shader's
// clipped, inflated bounds including the sampling margin. A non-stencil
// warp outside these bounds only stores its already quantized backdrop.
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

fn dirty_tiles(size: (u32, u32), old: &[Draw], now: &[Draw], current: &[u32]) -> Vec<usize> {
    // Compare immutable sources and uniform bits once per pair, never per
    // pixel. matches[i] identifies every exact counterpart in the old stack.
    let matches: Vec<u32> = now.iter().map(|draw| old.iter().enumerate().fold(0, |bits, (i, prior)| bits | (u32::from(draw.same(prior)) << i))).collect();
    coverage(size, old).into_iter().zip(current).enumerate().filter_map(|(i, (a, &b))| (!held(a, b, &matches)).then_some(i)).collect()
}

fn origin(i: usize, cols: u32) -> [f32; 2] {
    let i = i as u32;
    [(i % cols * SIDE) as f32, (i / cols * SIDE) as f32]
}

// Per layer, one list of origins for each of two private destination textures.
// Every tile starts with the bottom warp over transparent black (including
// vacated tiles). Alternate only for the layers that touch it. An even number
// of draws remaining after this one means we must write texture zero now,
// so the last write always lands there. No read of an uninitialized tile.
struct Routes {
    layers: Vec<[Vec<f32>; 2]>,
    warps: usize,
}

fn routes(cols: u32, layers: usize, current: &[u32], patch: Option<&[usize]>) -> Option<Routes> {
    let count = patch.map_or(current.len(), <[usize]>::len);
    let index = |i: usize| patch.map_or(i, |ids| ids[i]);
    let mask = |i| current[index(i)] | 1u32;
    // Bound extra dispatch and origin-upload costs. Dense overlap keeps the
    // shared origin list (or the full-frame kernel on a cold frame).
    let warps: usize = (0..count).map(|i| mask(i).count_ones() as usize).sum();
    if warps * 2 >= count * layers {
        return None;
    }
    let mut lists = vec![<[Vec<f32>; 2]>::default(); layers];
    for i in 0..count {
        let xy = origin(index(i), cols);
        let mut bits = mask(i);
        while bits != 0 {
            let layer = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            lists[layer][(bits.count_ones() & 1) as usize].extend(xy);
        }
    }
    Some(Routes { layers: lists, warps })
}

fn replay(e: &mut Enc, stack: &[Draw], sources: Vec<Arc<Buf>>, clear: GpuImage, prior: Option<&GpuImage>, routes: Routes) -> Option<GpuImage> {
    let (w, h) = (clear.width, clear.height);
    let targets = [e.scratch(w, h), e.scratch(w, h)];
    if let Some(old) = prior {
        e.copy_into(old, &targets[0], 0, 0);
    }
    for (i, ((draw, body), lists)) in stack.iter().zip(sources).zip(routes.layers).enumerate() {
        if lists.iter().all(Vec::is_empty) {
            continue;
        }
        e.g.check_health().ok()?;
        let src = e.g.upload_buf(&body)?;
        let mut reduced = Vec::new();
        let img = draw.plan.prefilter(e, &src, &mut reduced);
        for (dst, origins) in lists.into_iter().enumerate() {
            if origins.is_empty() {
                continue;
            }
            let backdrop = if i == 0 { &clear } else { &targets[1 - dst] };
            let images = KernelImages { src: img, aux: Some(backdrop), out: &targets[dst] };
            let data = e.data(&origins);
            e.dispatch("warp_tiles", &draw.plan.params, images, Some(&data), ((origins.len() / 2) as u32, 1));
        }
        e.mem_gate();
    }
    let [canvas, _] = targets;
    Some(canvas)
}

// draw_resident_fx leaves static stacks on the cached styled-buffer path.
// Limit this to local blurs with no secondary layer or temporal reads.
fn cached_source(r: &Renderer, ctx: &EvalCtx, l: &Layer) -> bool {
    let Some(fx) = l.effects().filter(|fx| l.switches.effects && !fx.children.is_empty()) else { return true };
    let local = fx.groups().filter(|g| g.enabled).all(|g| {
        let GroupKind::Effect { effect } = &g.kind else { return false };
        matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox")
    });
    local && r.layer_is_static(ctx, l)
}

/// Only replace the plain styled-buffer branch of the walk.
fn eligible(r: &Renderer, ctx: &EvalCtx, l: &Layer) -> bool {
    matches!(l.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text)
        && !l.is_3d()
        && !l.switches.adjustment
        && !l.blend_mode.is_stencil()
        && !l.preserve_transparency
        && l.track_matte.is_none()
        && r.can_preflight_layer(ctx, l)
        && r.single_placement(ctx, l)
        && r.quality(l) != Quality::Wireframe
        && !styles::active(ctx, l)
        && !r.paired_effect_motion(ctx, l)
        && cached_source(r, ctx, l)
}

/// The finished body includes masks and working-space conversion. Keep
/// sources alive during planning only, subject to the upload budget.
fn prepare(r: &Renderer, ctx: &EvalCtx, size: (u32, u32), mut budget: usize, layers: &[&Layer]) -> Option<(Vec<Draw>, Vec<Arc<Buf>>)> {
    let mut stack = Vec::new();
    let mut sources = Vec::new();
    for &layer in layers {
        let opacity = r.layer_opacity(ctx, layer);
        if opacity <= 0.0 || r.out_of_sight(ctx, layer, size) {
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

/// Return the number of visible layers consumed, including empty or offscreen
/// ones. A failed GPU operation after admission still fails the whole frame.
pub(crate) fn draw(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, size: (u32, u32), visible: &[&Layer]) -> Option<(usize, Option<GpuImage>)> {
    e.g.damage.as_ref()?;
    let (w, h) = size;
    if (!r.gpu_export && (e.g.damage_export_only || r.depth() != 0))
        || r.opts.roi.is_some()
        || r.cache.is_none()
        || r.profile.is_some()
        || e.g.deferred.is_some()
        || u64::from(w) * u64::from(h) * 16 > 128 << 20
    {
        return None;
    }
    // Stop before an unsupported draw. Never skip across a matte, adjustment,
    // 3D run or precomp. The movie sink can still fuse the final layer.
    let count = visible.iter().take(u32::BITS as usize).take_while(|l| eligible(r, ctx, l)).count();
    let partial = count != visible.len();
    // Preserve single-layer movie fusion and the opt-in preview policy.
    // Nested scheduling only pays off when routing can skip some layers.
    if (partial && (!r.gpu_export || count == 0)) || (e.g.damage_export_only && visible.len() < 2) || (r.depth() != 0 && count < 3) {
        return None;
    }
    let (stack, sources) = prepare(r, ctx, size, e.g.upload_budget(), &visible[..count])?;
    let image = draw_stack(e, r, size, stack, sources)?;
    Some((count, image))
}

fn draw_stack(e: &mut Enc, r: &Renderer, size: (u32, u32), stack: Vec<Draw>, sources: Vec<Arc<Buf>>) -> Option<Option<GpuImage>> {
    let cache = e.g.damage.as_ref()?;
    let (w, h) = size;
    let root = r.depth() == 0;
    let levels = r.pipe().levels;
    if stack.is_empty() {
        // The shared transparent image is already exact at every bit depth.
        // Stamp it for this encoder even if no GPU work needs submitting.
        let mut image = e.zeros(w, h);
        image.levels = levels;
        if !root {
            return Some(Some(image));
        }
        e.damage = Some(Arc::new(Frame {
            stack: stack.into(),
            image: image.clone(),
            changes: Vec::new(),
            #[cfg(test)]
            groups: 0,
            #[cfg(test)]
            warps: 0,
        }));
        return Some(Some(image));
    }
    // A flattened child can route its own sparse stack, but cannot consume
    // or publish the root's history or stamp a movie slot.
    let previous = if root { cache.lock().ok()?.clone() } else { None };
    let previous = previous.filter(|f| (f.image.width, f.image.height) == size && f.image.levels == levels);
    let cols = w.div_ceil(SIDE);
    let total = cols * h.div_ceil(SIDE);
    if let Some(old) = &previous
        && old.stack.len() == stack.len()
        && old.stack.iter().zip(&stack).all(|(a, b)| a.same(b))
    {
        return Some(Some(old.image.clone()));
    }
    let current = coverage(size, &stack);
    let mut patch = None;
    if let Some(old) = previous {
        let ids = dirty_tiles(size, &old.stack, &stack, &current);
        if ids.is_empty() {
            log::trace!(target: "effectcraft_gpu", "damage: held all {total} groups");
            return Some(Some(old.image.clone()));
        }
        if ids.len() * 2 < total as usize {
            patch = Some((old, ids));
        }
    }
    let count = patch.as_ref().map_or(total, |(_, ids)| ids.len() as u32);
    let can_tile = count <= e.g.device.limits().max_compute_workgroups_per_dimension;
    let routing = if can_tile && stack.len() > 2 { routes(cols, stack.len(), &current, patch.as_ref().map(|(_, ids)| ids.as_slice())) } else { None };
    let tiled = can_tile && (routing.is_some() || patch.is_some()) && e.g.has_kernel("warp_tiles");
    let groups = if tiled { count } else { total };
    let changes = patch.as_ref().filter(|_| tiled).map_or_else(Vec::new, |(old, ids)| Frame::changes_from(old, ids, cols));
    #[cfg(test)]
    let warps = routing.as_ref().filter(|_| tiled).map_or(groups as usize * stack.len(), |route| route.warps);
    let mut canvas = e.zeros(w, h);
    if let Some(route) = routing.filter(|_| tiled) {
        log::trace!(target: "effectcraft_gpu", "damage: {} warp groups over {groups}/{total} tiles for {} layers", route.warps, stack.len());
        let prior = patch.as_ref().map(|(old, _)| &old.image);
        let Some(result) = replay(e, &stack, sources, canvas, prior, route) else { return Some(None) };
        canvas = result;
    } else {
        let patch = patch.filter(|_| tiled).map(|(old, ids)| {
            let origins: Vec<_> = ids.into_iter().flat_map(|i| origin(i, cols)).collect();
            (old, e.data(&origins))
        });
        log::trace!(target: "effectcraft_gpu", "damage: {groups}/{total} groups per warp, {} layers", stack.len());
        for (i, (draw, body)) in stack.iter().zip(sources).enumerate() {
            let Ok(()) = e.g.check_health() else { return Some(None) };
            let Some(src) = e.g.upload_buf(&body) else { return Some(None) };
            let mut reduced = Vec::new();
            let img = draw.plan.prefilter(e, &src, &mut reduced);
            let out = e.scratch(w, h);
            if let Some((old, data)) = &patch {
                if i + 1 == stack.len() {
                    e.copy_into(&old.image, &out, 0, 0);
                }
                let images = KernelImages { src: img, aux: Some(&canvas), out: &out };
                e.dispatch("warp_tiles", &draw.plan.params, images, Some(data), (groups, 1));
            } else {
                e.pixels("warp_blend", &draw.plan.params, img, Some(&canvas), &out, None);
            }
            canvas = out;
            e.mem_gate();
        }
    }
    canvas.levels = levels;
    if !root {
        return Some(Some(canvas));
    }
    canvas.escape();
    e.damage = Some(Arc::new(Frame {
        stack: stack.into(),
        changes,
        image: canvas.clone(),
        #[cfg(test)]
        groups: groups as usize,
        #[cfg(test)]
        warps,
    }));
    Some(Some(canvas))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gpu;
    use crate::tests::{Pattern, Scene, gpu, set, v3};
    use effectcraft_color::BlendMode;
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::BitDepth;
    use effectcraft_render::{Accelerator, Backend, LayerCache, RenderOpts};
    use effectcraft_time::Tick;

    fn dirty(size: (u32, u32), old: &[Draw], now: &[Draw]) -> Vec<f32> {
        dirty_tiles(size, old, now, &coverage(size, now)).into_iter().flat_map(|i| origin(i, size.0.div_ceil(SIDE))).collect()
    }

    fn draw_at(body: &Arc<Buf>, bounds: [u32; 4], opacity: f32) -> Draw {
        let mut params = crate::context::Params::default();
        params.f[3][0] = opacity;
        params.f[4] = bounds.map(|n| n as f32);
        Draw { source: Arc::downgrade(body), plan: WarpPlan { params, depth: 0 } }
    }

    #[test]
    fn a_slot_without_history_requires_exact_draws_or_both_footprints() {
        let a = Arc::new(Buf::default());
        let b = Arc::new(Buf::default());
        let left = [2, 9, 7, 12];
        let right = [65, 17, 71, 21];
        let old = [draw_at(&a, left, 0.5)];
        assert_eq!(endpoints(&old, &[draw_at(&a, left, 0.5)]), Change::Same);
        assert_eq!(endpoints(&old, &[]), Change::Unknown);
        assert_eq!(endpoints(&old, &[draw_at(&b, left, 0.5)]), Change::Bounds(left));
        let almost = f32::from_bits(0.5f32.to_bits() + 1);
        assert_eq!(endpoints(&old, &[draw_at(&a, left, almost)]), Change::Bounds(left));
        assert_eq!(endpoints(&old, &[draw_at(&a, right, 0.5)]), Change::Bounds([2, 9, 71, 21]));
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

    #[test]
    fn uhd_route_leaves_each_card_over_its_own_backdrop_in_the_final_texture() {
        let body = Arc::new(Buf::default());
        let size = (3840, 2160);
        let mut stack = vec![draw_at(&body, [0, 0, size.0, size.1], 0.75)];
        for i in 0..31 {
            let (x, y) = ((i % 8) * 400, (i / 8) * 300);
            stack.push(draw_at(&body, [x, y, x + 128, y + 128], 0.5));
        }
        let current = coverage(size, &stack);
        let cols = size.0.div_ceil(SIDE);
        let plan = routes(cols, stack.len(), &current, None).unwrap();
        eprintln!("UHD cards: {} routed warp groups vs {} dense", plan.warps, stack.len() * current.len());
        let mut textures = [vec![None; current.len()], vec![None; current.len()]];
        for (i, lists) in plan.layers.iter().enumerate() {
            for (target, origins) in lists.iter().enumerate() {
                for &[x, y] in origins.as_chunks::<2>().0 {
                    let id = ((y as u32 / SIDE) * cols + x as u32 / SIDE) as usize;
                    let previous = if i == 0 { 0 } else { textures[1 - target][id].expect("uninitialized tile") };
                    textures[target][id] = Some(previous | (1u32 << i));
                }
            }
        }
        assert!(textures[0].iter().zip(current).all(|(result, mask)| *result == Some(mask)));
        assert!(routes(cols, stack.len(), &[u32::MAX; 8], None).is_none(), "dense overlap must decline");
    }

    #[test]
    fn routed_translucent_cards_and_title_match_dense_on_cold_move_and_erase() {
        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        let tiled = Gpu::from_context(ctx);
        let full = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let mut s = Scene::new(BitDepth::Bpc32);
        for i in 0..16 {
            let mut layer = s.solid([0.025 * i as f32, 0.15, 0.85], 7, 5);
            set(&mut layer, "transform/opacity", Value::Scalar(42.0));
            set(&mut layer, "transform/position", v3(8.0 + 16.0 * f64::from(i % 5), 8.0 + 16.0 * f64::from(i / 5)));
            if i == 2 {
                layer.props.prop_mut("transform/position").unwrap().keys =
                    vec![Keyframe::new(Tick::ZERO, v3(96.0, 60.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(8.5, 8.75))];
                layer.out_point = Tick::from_seconds_f64(0.75);
            }
            s.push(layer);
        }
        let mut title = effectcraft_project::build::layer(&mut s.p, &s.comp, "Title", LayerSource::Text, (97, 61), None);
        set(&mut title, "text/sourceText", Value::Text(Box::new(effectcraft_keyframe::TextDoc { text: "Tile".into(), size: 12.0, ..Default::default() })));
        set(&mut title, "transform/position", v3(4.0, 13.0));
        s.push(title);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        for time in [0.0, 0.5, 0.8, 0.0] {
            let t = Tick::from_seconds_f64(time);
            let got = tiled.render(&r, s.cid, t).unwrap();
            let want = full.render(&r, s.cid, t).unwrap();
            assert!(got == want, "route mismatch at {time}");
            assert_eq!(got.data.last().unwrap()[3] > 0.0, time == 0.0, "vacated corner at {time}");
            let frame = tiled.ctx.damage.as_ref().unwrap().lock().unwrap().clone().unwrap();
            assert!(frame.warps < frame.groups * frame.stack.len(), "all layers ran at {time}");
            eprintln!("cards and title at {time}: {} warp groups vs {} all-layer in {} tiles", frame.warps, frame.groups * frame.stack.len(), frame.groups);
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
    fn parented_blends_and_cached_blur_follow_the_full_gpu_walk() {
        use effectcraft_project::{Expression, Property, build};

        struct Host;
        impl effectcraft_render::ExprHost for Host {
            fn eval(&self, _: &EvalCtx, _: &Layer, _: &Property, value: &Value) -> Result<Value, String> {
                Ok(value.clone())
            }
        }

        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        ctx.damage_export_only = true;
        let tiled = Gpu::from_context(ctx);
        let dense = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let mut s = scene(BitDepth::Bpc16);
        let mut parent = build::layer(&mut s.p, &s.comp, "Parent", LayerSource::Null, (100, 100), None);
        set(&mut parent, "transform/anchor", v3(0.0, 0.0));
        parent.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, v3(0.0, 0.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(21.5, 8.25))];
        let pid = s.push(parent);
        let mut blur = s.solid([0.7, 0.2, 0.5], 19, 13);
        blur.blend_mode = BlendMode::Screen;
        s.effect(&mut blur, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
        s.push(blur);
        for mode in [BlendMode::Multiply, BlendMode::Dissolve] {
            let mut over = s.solid([0.6, 0.8, 0.2], 17, 9);
            over.parent = Some(pid);
            over.blend_mode = mode;
            set(&mut over, "transform/opacity", Value::Scalar(58.0));
            s.push(over);
        }
        for live in [false, true] {
            if live {
                let layer = s.p.comp_mut(s.cid).unwrap().layers.iter_mut().find(|l| l.id == pid).unwrap();
                layer.props.prop_mut("transform/position").unwrap().expr = Some(Expression { text: "value".into(), enabled: true });
            }
            let cache = LayerCache::new(8 << 20);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
            r.cache = Some(&cache);
            r.gpu_export = true;
            r.expr = Some(&Host);
            for t in [Tick::ZERO, Tick::from_seconds_f64(0.5)] {
                assert_eq!(tiled.render(&r, s.cid, t).unwrap(), dense.render(&r, s.cid, t).unwrap());
                let history = tiled.ctx.damage.as_ref().unwrap().lock().unwrap();
                let stack = &history.as_ref().unwrap().stack;
                let contains = |mode| stack.iter().any(|d| d.plan.params.u[0][0] == crate::ops::mode_id(mode));
                assert!(contains(BlendMode::Screen));
                assert_eq!(contains(BlendMode::Dissolve), !live);
            }
        }
    }

    #[test]
    fn automatic_export_reuses_logged_deep_frames_without_enabling_preview_reuse() {
        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        ctx.damage_export_only = true;
        let tiled = Gpu::from_context(ctx);
        let s = scene(BitDepth::Bpc16);
        let cache = LayerCache::new(8 << 20);
        let reads = effectcraft_render::reads::ReadLog::new();
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
        r.cache = Some(&cache);
        r.reads = Some(&reads);
        r.accel = Some(&tiled);
        let bg = [0.1, 0.3, 0.6];
        let pack = |r: &Renderer| tiled.comp_frame_main10(r, s.cid, Tick::ZERO, bg).unwrap().finish().unwrap();
        let expected = pack(&r);
        let history = || tiled.ctx.damage.as_ref().unwrap().lock().unwrap().clone();
        assert!(history().is_none());
        // A short, non-strict export has no job number or probe warm-up.
        r.gpu_export = true;
        assert_eq!(pack(&r), expected);
        assert!(history().is_some());
        let first = tiled.ctx.packed_movie_traffic();
        assert_eq!(pack(&r), expected);
        let second = tiled.ctx.packed_movie_traffic();
        assert!(second.held_pixels > first.held_pixels);
        assert_eq!(second.submissions, first.submissions);
    }

    #[test]
    fn held_export_backdrop_does_not_freeze_a_moving_matte_or_movie_tail() {
        use effectcraft_project::{MatteKind, TrackMatte};

        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        ctx.damage_export_only = true;
        let tiled = Gpu::from_context(ctx);
        let dense = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let history = || tiled.ctx.damage.as_ref().unwrap().lock().unwrap().clone().unwrap();
        for matte in [false, true] {
            let mut s = scene(BitDepth::Bpc16);
            let comp = s.p.comp_mut(s.cid).unwrap();
            comp.enable_motion_blur = true;
            set(&mut comp.layers[0], "transform/opacity", Value::Scalar(51.0));
            for layer in &mut comp.layers {
                layer.switches.motion_blur = true;
                layer.props.prop_mut("transform/position").unwrap().keys.clear();
            }
            // A skipped draw is still part of the prefix. Resuming by the
            // number of warps would draw the translucent cover twice.
            let mut hidden = s.solid([0.4, 0.1, 0.7], 7, 7);
            set(&mut hidden, "transform/position", v3(-40.0, -40.0));
            s.p.comp_mut(s.cid).unwrap().layers.insert(1, hidden);
            let mut top = s.footage(19, 13);
            top.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(15.0, 13.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(75.0, 41.0))];
            if matte {
                let mut mask = s.solid([0.7, 0.2, 0.4], 17, 15);
                mask.switches.video = false;
                top.track_matte = Some(TrackMatte { layer: s.push(mask), kind: MatteKind::LumaInverted });
                top.switches.motion_blur = true;
                top.blend_mode = BlendMode::Screen;
            }
            s.push(top);
            let cache = LayerCache::new(8 << 20);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: true, ..Default::default() });
            r.cache = Some(&cache);
            r.gpu_export = true;
            r.job = Some(17);
            let render = |time| {
                let t = Tick::from_seconds_f64(time);
                let pack = |device: &Gpu| device.comp_frame_main10(&r, s.cid, t, [0.2, 0.4, 0.9]).unwrap().finish().unwrap();
                let result = pack(&tiled);
                assert_eq!(result, pack(&dense));
                result
            };
            let start = render(0.1);
            let base = history();
            let before = tiled.ctx.packed_movie_traffic();
            assert_ne!(start, render(0.4));
            assert!(Arc::ptr_eq(&base, &history()));
            assert_eq!(before.held_pixels, tiled.ctx.packed_movie_traffic().held_pixels);
            assert_eq!(start, render(0.1));
        }
    }

    #[test]
    fn nested_export_cards_cannot_replace_the_submitted_root_backdrop() {
        use effectcraft_color::Label;
        use effectcraft_project::{Comp, ItemKind, build};
        use effectcraft_time::FrameRate;

        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        ctx.damage_export_only = true;
        let tiled = Gpu::from_context(ctx);
        let dense = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let mut s = scene(BitDepth::Bpc32);
        let child = Comp::new(63, 47, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let item = s.p.add_item("Cards", Label::Sandstone, None, ItemKind::Comp(child.into()));
        for i in 0..8 {
            let mut card = s.solid([0.1, 0.2, 0.7], 5, 3);
            set(&mut card, "transform/position", v3(7.5 + 16.0 * f64::from(i % 4), 8.5 + 16.0 * f64::from(i / 4)));
            s.p.comp_mut(item).unwrap().layers.push(card);
        }
        let pre = build::layer(&mut s.p, &s.comp, "Nested", LayerSource::Comp { item }, (63, 47), None);
        let id = s.push(pre);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..Default::default() });
        r.cache = Some(&cache);
        r.gpu_export = true;
        let t = Tick::ZERO;
        let image = tiled.render(&r, s.cid, t).unwrap();
        assert_eq!(image, dense.render(&r, s.cid, t).unwrap());
        let history = || tiled.ctx.damage.as_ref().unwrap().lock().unwrap().clone().unwrap();
        let root = history();
        assert_eq!((root.image.width, root.image.height), (image.width, image.height));
        let outer = r.eval_ctx(s.cid, t).unwrap();
        let (sub, cid, at, _) = r.precomp_source(&outer, outer.comp.layer(id).unwrap()).unwrap();
        let inner = sub.eval_ctx(cid, at).unwrap();
        let visible = sub.visible_layers(&inner);
        let mut e = Enc::new(tiled.context());
        let (count, child) = draw(&mut e, &sub, &inner, (63, 47), &visible).unwrap();
        assert_eq!(count, visible.len());
        let child = e.download(&child.unwrap()).unwrap();
        assert_eq!(child, dense.render(&sub, cid, at).unwrap());
        assert!(Arc::ptr_eq(&root, &history()));
    }

    #[test]
    fn returned_movie_slot_holds_only_the_identical_pack() {
        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        let tiled = Gpu::from_context(ctx);
        let s = scene(BitDepth::Bpc32);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        let bg = [0.2, 0.4, 0.9];
        let deep = |bg| tiled.comp_frame_main10(&r, s.cid, Tick::ZERO, bg).unwrap().finish().unwrap();
        let first = deep(bg);
        let before = tiled.ctx.packed_movie_traffic();
        assert_eq!(deep(bg), first);
        let held = tiled.ctx.packed_movie_traffic();
        assert!(held.held_pixels > before.held_pixels && held.map_bytes > before.map_bytes);
        assert_eq!(held.submissions, before.submissions);
        assert_eq!(held.staging_writes, before.staging_writes);
        assert_ne!(deep([0.8, 0.4, 0.9]), first, "background leaked through a hold");
        assert_eq!(deep(bg), first);
        // Same sample width and storage size, different RGB quantization.
        let byte = effectcraft_raster::yuv::Codes420::Ten.into();
        let got = tiled.comp_frame_yuv420(&r, s.cid, Tick::ZERO, bg, byte).unwrap().finish().unwrap();
        let want = g.comp_frame_yuv420(&r, s.cid, Tick::ZERO, bg, byte).unwrap().finish().unwrap();
        assert_eq!(got, want);
        assert_eq!(tiled.ctx.packed_movie_traffic().held_pixels, held.held_pixels);
        tiled.ctx.clear_uploads();
        assert_eq!(deep(bg), first);
        assert_eq!(tiled.ctx.packed_movie_traffic().held_pixels, held.held_pixels);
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
