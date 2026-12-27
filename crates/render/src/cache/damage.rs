//! What changed between two frames of one unchanged project (an export): only that part of the
//! second one has to be drawn, the rest is the first one's.
//!
//! A layer draws inside a rectangle of the canvas known from its buffers and placement, and
//! blends pixel by pixel with what lies below. So a pixel outside the rectangles of every layer
//! that changed, at both times, has the same layers in the same state under it and is the same.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use effectcraft_effects::Buf;
use effectcraft_project::{FootageKind, GroupKind, ItemKind, Layer, LayerSource, Quality};
use effectcraft_time::Tick;
use rayon::prelude::*;

use super::held::Walk;
use super::{mask_motion_blur, reads_comp_scene};
use crate::color::PxRect;
use crate::eval::EvalCtx;
use crate::{Image, Renderer, cache, styles};

/// The part of a frame that differs from another frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    Nothing,
    Rect(PxRect),
    /// All of it, or not known.
    Whole,
}

/// Where layers were drawn, by what they showed (the frame before a frame is mostly looked at
/// already, when its own damage was found).
#[derive(Default)]
pub struct DrawnRects(Mutex<HashMap<u64, PxRect>>);

const MAX_RECTS: usize = 1 << 14;

/// Unconditional for every parameter setting. No host, mask, coordinate,
/// scale or neighbouring pixel reads. Time and seed are fixed for each run.
/// Keep spatial variants (e.g. feathered keys) and file readers out.
const POINTWISE: &[&str] = &[
    "ec.channel.arithmetic",
    "ec.channel.invert",
    "ec.channel.removecolormatting",
    "ec.channel.shiftchannels",
    "ec.channel.solidcomposite",
    "ec.color.blackwhite",
    "ec.color.brightnesscontrast",
    "ec.color.broadcast",
    "ec.color.cccolorneutralizer",
    "ec.color.cccoloroffset",
    "ec.color.cctoner",
    "ec.color.changecolor",
    "ec.color.changetocolor",
    "ec.color.channelmixer",
    "ec.color.colorbalance",
    "ec.color.colorbalancehls",
    "ec.color.curves",
    "ec.color.exposure",
    "ec.color.gammapedestalgain",
    "ec.color.huesaturation",
    "ec.color.leavecolor",
    "ec.color.levels",
    "ec.color.levelsic",
    "ec.color.photofilter",
    "ec.color.psarbitrarymap",
    "ec.color.selectivecolor",
    "ec.color.tint",
    "ec.color.tritone",
    "ec.color.vibrance",
    "ec.color.videolimiter",
    "ec.control.angle",
    "ec.control.checkbox",
    "ec.control.color",
    "ec.control.dropdown",
    "ec.control.layer",
    "ec.control.point",
    "ec.control.point3d",
    "ec.control.slider",
    "ec.control.stereo3d",
    "ec.key.colorrange",
    "ec.key.extract",
    "ec.key.linearcolor",
    "ec.key.spill",
    "ec.key.unmult",
    "ec.stylize.ccthreshold",
    "ec.stylize.ccthresholdrgb",
    "ec.stylize.posterize",
    "ec.stylize.strobe",
    "ec.stylize.threshold",
    "ec.utility.ccoverbrights",
    "ec.utility.cineon",
    "ec.utility.hdrcompander",
    "ec.utility.hdrcompression",
];

/// Does the effect make each pixel of that pixel alone?
pub fn pointwise_effect(id: &str) -> bool {
    POINTWISE.contains(&id)
}

/// Does the adjustment layer change each pixel by that pixel alone? (Not with expressions: each
/// part of the picture would run them again, and they may keep state.)
pub fn pointwise(layer: &Layer) -> bool {
    // Only Dissolve needs the canvas coordinates for its noise.
    use effectcraft_color::BlendMode;
    !matches!(layer.blend_mode, BlendMode::Dissolve | BlendMode::DancingDissolve)
        && layer.effects().is_none_or(|fx| {
            !layer.switches.effects
                || !fx.any_prop(&mut |p| p.has_expression())
                    && fx.groups().all(|g| !g.enabled || matches!(&g.kind, GroupKind::Effect { effect } if pointwise_effect(effect)))
        })
}

fn area(r: PxRect) -> u64 {
    u64::from(r.x1.saturating_sub(r.x0)) * u64::from(r.y1.saturating_sub(r.y0))
}

/// `r` grown to even pixels (whole 4:2:0 chroma cells) inside `w` × `h`.
fn even(r: PxRect, w: u32, h: u32) -> PxRect {
    PxRect { x0: r.x0 & !1, y0: r.y0 & !1, x1: r.x1.next_multiple_of(2).min(w), y1: r.y1.next_multiple_of(2).min(h) }
}

const MAX_BOUNDS: usize = 32;
// A 40-layer scene already has 80 old/new landings. Keep the quadratic
// split search capped independently from the bounded footprint list.
const MAX_CENSUS: usize = 128;

/// One outer damage walk. A missing list means unknown, never zero damage.
pub struct DamageRegions {
    pub damage: Damage,
    pub pair: Option<[PxRect; 2]>,
    pub footprints: Option<Vec<PxRect>>,
}

#[derive(Default)]
struct Footprints {
    rects: Vec<PxRect>,
    wide: bool,
}

/// Try cuts at footprint edges on both axes. Never bisect a footprint, even
/// its chroma padding. Bound the quadratic search and require a substantial
/// saving to pay for visiting the layer stack twice.
fn separate(full: PxRect, bounds: &[PxRect]) -> Option<[PxRect; 2]> {
    if !(2..=MAX_BOUNDS).contains(&bounds.len()) || area(full) < 256 * 256 {
        return None;
    }
    let mut best = None;
    let mut cost = area(full) / 2;
    for horizontal in [false, true] {
        let edges = |r: PxRect| if horizontal { (r.y0, r.y1) } else { (r.x0, r.x1) };
        'cut: for &edge in bounds {
            let cut = edges(edge).1;
            let mut sides: [Option<PxRect>; 2] = [None, None];
            for &r in bounds {
                let (lo, hi) = edges(r);
                if lo < cut && cut < hi {
                    continue 'cut;
                }
                let side = &mut sides[usize::from(lo >= cut)];
                *side = Some(side.map_or(r, |a| crate::layers::join_rect(a, r)));
            }
            if let [Some(a), Some(b)] = sides
                && area(a) + area(b) < cost
            {
                cost = area(a) + area(b);
                best = Some([a, b]);
            }
        }
    }
    best
}

/// Sweep the projections of complete, padded footprints. A gap is a safe
/// boundary along the entire axis. A fifth group rejects that axis outright.
fn bands(full: PxRect, bounds: &[PxRect]) -> Option<Vec<PxRect>> {
    if !(2..=MAX_CENSUS).contains(&bounds.len()) || area(full) < 256 * 256 {
        return None;
    }
    let mut sorted = bounds.to_vec();
    let mut best = None;
    let mut cost = u128::from(area(full)) * 2;
    'axis: for horizontal in [false, true] {
        let edges = |r: PxRect| if horizontal { (r.y0, r.y1) } else { (r.x0, r.x1) };
        sorted.sort_unstable_by_key(|&r| edges(r).0);
        let mut groups = Vec::with_capacity(4);
        for &r in &sorted {
            if let Some(last) = groups.last_mut()
                && edges(r).0 <= edges(*last).1
            {
                *last = crate::layers::join_rect(*last, r);
                continue;
            }
            if groups.len() == 4 {
                continue 'axis;
            }
            groups.push(r);
        }
        // Save at least a third of the box to pay for repeated stack walks.
        let pixels = groups.iter().map(|&r| u128::from(area(r))).sum::<u128>();
        if groups.len() >= 2 && pixels * 3 < cost {
            cost = pixels * 3;
            best = Some(groups);
        }
    }
    best
}

impl<'a> Renderer<'a> {
    /// Bound every listed shape at both samples, without pruning by cache key.
    /// The caller must separately establish that the rest of the stack is
    /// unchanged and cannot spread damage (for instance via an adjustment).
    pub fn shape_damage(&self, comp: effectcraft_project::ItemId, before: Tick, t: Tick, shapes: &[effectcraft_project::LayerId]) -> Option<PxRect> {
        let comp_ref = self.project.comp(comp)?;
        let (w, h) = crate::frame_size(comp_ref.width, comp_ref.height, self.opts.scale);
        if self.opts.roi.is_some() || self.clip.is_some() || self.depth != 0 {
            return None;
        }
        let mut all = None;
        for time in [before, t] {
            let ctx = self.ctx(comp, comp_ref, time);
            for &id in shapes {
                let layer = comp_ref.layer(id)?;
                if !matches!(layer.source, LayerSource::Shape) || !layer.is_active_at(time) || layer.switches.motion_blur || !self.bounded(layer) {
                    return None;
                }
                let r = self.drawn_rect(&ctx, layer, 0, None, (w, h))?;
                if area(r) > 0 {
                    all = Some(all.map_or(r, |a| crate::layers::join_rect(a, r)));
                }
            }
        }
        let rect = even(all?, w, h);
        (area(rect) * 4 < u64::from(w) * u64::from(h) * 3).then_some(rect)
    }

    /// What of `comp`'s frame at `t` differs from its frame at `before`, in canvas pixels grown
    /// to even ones. Only for the CPU compositor.
    pub fn damage(&self, comp: effectcraft_project::ItemId, before: Tick, t: Tick, rects: &DrawnRects) -> Damage {
        self.find_damage(comp, before, t, rects, None).unwrap_or(Damage::Whole)
    }

    /// The usual damage result and, where two independent clips suffice, a
    /// cheaper cover of the same changed pixels. Only collect outer coordinates.
    pub fn split_damage(&self, comp: effectcraft_project::ItemId, before: Tick, t: Tick, rects: &DrawnRects) -> (Damage, Option<[PxRect; 2]>) {
        let plan = self.damage_regions(comp, before, t, rects);
        (plan.damage, plan.pair)
    }

    /// Report the actual padded footprints from the same walk that decides
    /// what to draw. A failed walk cannot certify even an observed prefix.
    pub fn damage_regions(&self, comp: effectcraft_project::ItemId, before: Tick, t: Tick, rects: &DrawnRects) -> DamageRegions {
        let mut bounds = Footprints::default();
        let Some(damage) = self.find_damage(comp, before, t, rects, Some(&mut bounds)) else {
            return DamageRegions { damage: Damage::Whole, pair: None, footprints: None };
        };
        let pair = match damage {
            Damage::Rect(full) => separate(full, &bounds.rects).filter(|_| bounds.wide || self.can_split(comp, full)),
            _ => None,
        };
        DamageRegions { damage: if bounds.wide { Damage::Whole } else { damage }, pair, footprints: (bounds.rects.len() <= MAX_CENSUS).then_some(bounds.rects) }
    }

    /// Extend the two-region plan only for complete, local transitions.
    /// Whole-frame fallbacks cannot establish a safe footprint list here.
    pub fn damage_bands(&self, comp: effectcraft_project::ItemId, plan: &DamageRegions) -> Option<Vec<PxRect>> {
        let Damage::Rect(full) = plan.damage else { return None };
        let clips = bands(full, plan.footprints.as_deref()?)?;
        self.can_split(comp, full).then_some(clips)
    }

    // Each half revisits the stack. Require the fixed crop proof too,
    // excluding stateful expressions, external reads and spatial effects.
    fn can_split(&self, comp: effectcraft_project::ItemId, full: PxRect) -> bool {
        let mut view = Renderer { ..*self };
        view.clip_output(comp, full)
    }

    /// An otherwise unbounded spatial adjustment cannot enlarge damage
    /// above the same opaque cut in both pictures. Keep the cover itself
    /// in the comparison, including every contributor to a panel union.
    fn hidden_blur_end(&self, now: &EvalCtx, then: &EvalCtx, above: &[&Layer], below: &[&Layer], size: (u32, u32)) -> Option<usize> {
        if self.job.is_none() || self.opts.backend != crate::Backend::Cpu || self.depth != 0 || self.pipe.levels.is_none() || self.active_accel().is_some() {
            return None;
        }
        let cut = self.covered_below(now, above, size);
        if cut == 0 || self.covered_below(then, below, size) != cut || !std::ptr::eq(*above.get(cut)?, *below.get(cut)?) {
            return None;
        }
        if !above[..cut].iter().zip(&below[..cut]).all(|(&a, &b)| {
            std::ptr::eq(a, b)
                && matches!(a.source, LayerSource::Solid { item } if self.proxy_for(item).is_none())
                && self.independent_2d(now, a)
                && a.track_matte.is_none()
                && !a.switches.collapse
                && !a.props.any_animated()
                && a.layer_styles().is_none()
                && crate::pipeline::local_blur_stack(a)
        }) {
            return None;
        }
        above[cut..].iter().chain(&below[cut..]).all(|l| l.track_matte.is_none() && self.bounded(l)).then_some(cut)
    }

    fn find_damage(&self, comp: effectcraft_project::ItemId, before: Tick, t: Tick, rects: &DrawnRects, mut bounds: Option<&mut Footprints>) -> Option<Damage> {
        // (the frame before may lack a picture that can be read by now)
        if self.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed)) {
            return None;
        }
        let now = self.ctx(comp, self.project.comp(comp)?, t);
        let then = now.at(before);
        let (w, h) = crate::frame_size(now.comp.width, now.comp.height, self.opts.scale);
        let blurred = self.opts.motion_blur && self.comp_motion_blur(&now);
        let (above, below) = (self.visible_layers(&now), self.visible_layers(&then));
        // Changes above a fixed backdrop cannot feed back through its blur.
        if self.opts.roi.is_some() {
            return None;
        }
        let mut start = self.shared_backdrop_end(&now, &then, &above, &below).unwrap_or(0);
        if !above[start..].iter().chain(&below[start..]).all(|l| self.bounded(l)) {
            if start != 0 {
                return None;
            }
            start = self.hidden_blur_end(&now, &then, &above, &below, (w, h))?;
        }
        let (above, below) = (&above[start..], &below[start..]);
        // (a layer is found by its id)
        let mut ids = std::collections::HashSet::new();
        if !now.comp.layers.iter().all(|l| ids.insert(l.id)) {
            return None;
        }
        let (mut walk_now, mut walk_then) = (Walk::between_frames(self), Walk::between_frames(self));
        let mut all: Option<PxRect> = None;
        let mut add = |r: PxRect| -> Option<()> {
            if area(r) > 0 {
                all = Some(all.map_or(r, |a| crate::layers::join_rect(a, r)));
                // Keep one overflow entry so a prefix can never become a proof.
                if let Some(b) = bounds.as_deref_mut()
                    && b.rects.len() <= MAX_CENSUS
                {
                    b.rects.push(even(r, w, h));
                }
            }
            // Two distant marks can span the canvas. Continue beyond the
            // ordinary cutoff only for a local stack and a complete list.
            if let Some(a) = all
                && area(a) * 4 >= u64::from(w) * u64::from(h) * 3
            {
                let b = bounds.as_deref_mut()?;
                if b.rects.len() > MAX_BOUNDS || (!b.wide && !self.can_split(comp, a)) {
                    return None;
                }
                b.wide = true;
            }
            Some(())
        };
        for l in above {
            let present = below.iter().any(|b| b.id == l.id);
            if present && let Some(r) = self.solid_matte_damage(&then, &now, l, (w, h)) {
                add(r)?;
                continue;
            }
            let key = walk_now.alone(&now, l, blurred)?;
            let old = if present { Some(walk_then.alone(&then, l, blurred)?) } else { None };
            // A blurred layer shows its motion around the time, which its key does not hold.
            let moving = blurred && (l.switches.motion_blur || mask_motion_blur(l, true)) && animated(&now, l);
            if old == Some(key) && !moving {
                continue;
            }
            if l.switches.adjustment {
                return None;
            }
            if old.is_some()
                && !moving
                && let Some(r) = self.changed_inside(&then, &now, l, rects)
            {
                add(r)?;
                continue;
            }
            // (nothing is kept under a blurred layer's key)
            let store = (!moving).then_some(rects);
            add(self.drawn_rect(&now, l, key, store, (w, h))?)?;
            if let Some(old) = old {
                add(self.drawn_rect(&then, l, old, store, (w, h))?)?;
            }
        }
        for l in below.iter().filter(|b| !above.iter().any(|a| a.id == b.id)) {
            if l.switches.adjustment {
                return None;
            }
            let moving = blurred && (l.switches.motion_blur || mask_motion_blur(l, true));
            let key = walk_then.alone(&then, l, blurred)?;
            add(self.drawn_rect(&then, l, key, (!moving).then_some(rects), (w, h))?)?;
        }
        Some(all.map_or(Damage::Nothing, |r| Damage::Rect(even(r, w, h))))
    }

    /// Outside both matte landings the multiplier is unchanged, even for
    /// inverted mattes. Only use that fact for a fixed fill visible at both
    /// times. A blurred provider cannot be compared by its centre key.
    fn solid_matte_damage(&self, then: &EvalCtx, now: &EvalCtx, fill: &Layer, (w, h): (u32, u32)) -> Option<PxRect> {
        let (matte, _) = self.track_matte(now, fill)?;
        let bare_solid = |l: &Layer| {
            matches!(l.source, LayerSource::Solid { .. })
                && self.independent_2d(now, l)
                && self.bounded(l)
                && l.layer_styles().is_none()
                && l.masks().is_none_or(|g| g.children.is_empty())
        };
        let no_effects = |l: &Layer| l.effects().is_none_or(|g| g.children.is_empty());
        // bounded() admits only pointwise adjustments. Their backdrop's
        // damage is already in the union, and the matte can only change
        // the mix inside its old or new landing. A pointwise effect can
        // still read the clock (Strobe) even without a single keyframe.
        if self.pipe.levels.is_none()
            || self.active_accel().is_some()
            || !bare_solid(fill)
            || fill.props.any_animated()
            || (fill.switches.adjustment && super::time_dependent(fill, true))
            || (!fill.switches.adjustment && !no_effects(fill))
            || !bare_solid(matte)
            || matte.switches.adjustment
            || !no_effects(matte)
            || matte.track_matte.is_some()
            || cache::has_expression(&matte.props)
        {
            return None;
        }
        // Use exactly the scaled grid of source_with, without allocating
        // either solid's pixels. The dimensions also drive adaptive sampling.
        let geometry = |l| {
            let grid = self.solid_grid(l)?;
            Some(Buf { img: Image { width: grid.width, height: grid.height, data: vec![] }, scale: grid.scale, offset: [0.0; 2] })
        };
        let buf = geometry(matte)?;
        let empty = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };
        let pose = |ctx: &EvalCtx| matte.is_active_at(ctx.time).then(|| (ctx.opacity(matte), self.placement(ctx, matte, &buf)));
        let (a, b) = (pose(then), pose(now));
        if let (Some((oa, pa)), Some((ob, pb))) = (&a, &b)
            && oa.to_bits() == ob.to_bits()
            && pa.matrices.len() == pb.matrices.len()
            && pa.matrices.iter().zip(&pb.matrices).all(|(x, y)| x.0.iter().flatten().zip(y.0.iter().flatten()).all(|(u, v)| u.to_bits() == v.to_bits()))
        {
            return Some(empty);
        }
        let mut changed = empty;
        for (opacity, at) in [a, b].into_iter().flatten() {
            if !opacity.is_finite() || !at.matrices.iter().all(|m| m.is_affine() && m.0.iter().flatten().all(|v| v.is_finite())) {
                return None;
            }
            changed = crate::layers::join_rect(changed, crate::layers::land_rect(&at, &buf, w, h));
        }
        // A large provider must not enlarge the old small-fill bound.
        let body = geometry(fill)?;
        Some(changed.intersect(crate::layers::land_rect(&self.placement(now, fill, &body), &body, w, h)))
    }

    /// The canvas pixels that change with the comp shown by a precomp layer that is otherwise the
    /// same and plainly placed at both times.
    fn changed_inside(&self, then: &EvalCtx<'a>, now: &EvalCtx<'a>, layer: &'a Layer, rects: &DrawnRects) -> Option<PxRect> {
        let (a, b) = (self.plain_nested(then, layer)?, self.plain_nested(now, layer)?);
        if a.item != b.item || a.at != b.at || then.opacity(layer) != now.opacity(layer) {
            return None;
        }
        let r = match b.sub.find_damage(b.item, a.time, b.time, rects, None)? {
            Damage::Nothing => PxRect { x0: 0, y0: 0, x1: 0, y1: 0 },
            Damage::Rect(r) => r,
            Damage::Whole => return None,
        };
        let (w, h) = crate::frame_size(now.comp.width, now.comp.height, self.opts.scale);
        let on = |v: u32, by: i64, most: u32| (i64::from(v) + by).clamp(0, i64::from(most)) as u32;
        let seen = PxRect { x0: on(r.x0, b.at.0, w), y0: on(r.y0, b.at.1, h), x1: on(r.x1, b.at.0, w), y1: on(r.y1, b.at.1, h) };
        (area(r) == 0 || area(seen) > 0 || !self.must_read(b.item)).then_some(seen)
    }

    /// Does drawing `layer`, whose picture lands in `r`, leave the rest of the canvas as it is, and
    /// must its track matte not be read even if it lands nowhere?
    fn stays_inside(&self, ctx: &EvalCtx<'a>, layer: &'a Layer, r: PxRect) -> bool {
        let matte = layer.track_matte.and_then(|m| ctx.comp.layer(m.layer)).filter(|m| m.id != layer.id);
        if area(r) == 0
            && let Some(m) = matte
            && self.vector_failure.is_some()
            && match m.source {
                LayerSource::Footage { .. } => true,
                LayerSource::Comp { item } => self.must_read(item),
                _ => false,
            }
        {
            return false;
        }
        // Without levels to round to, a matte or a canvas may hold values that are not finite, and
        // those times transparent black are not transparent.
        self.pipe.levels.is_some()
            || !layer.preserve_transparency
                && matte.is_none_or(|m| self.layer_buf(ctx, m).is_none_or(|b| b.img.data.par_iter().all(|p| p.iter().all(|v| v.is_finite()))))
    }

    /// Is there footage in the comp that fails the export when it can't be read? Then the comp is
    /// drawn (with the whole frame) even when what changed in it is out of sight.
    pub(crate) fn must_read(&self, comp: effectcraft_project::ItemId) -> bool {
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![comp];
        while let Some(comp) = todo.pop().filter(|_| self.vector_failure.is_some()) {
            if self.proxy_for(comp).is_some() {
                return true;
            }
            let Some(c) = self.project.comp(comp) else { continue };
            for l in &c.layers {
                match l.source {
                    // (Essential Properties may put a movie in place of a still)
                    LayerSource::Footage { item } if c.essential.is_some() || self.fails_unread(item) => return true,
                    LayerSource::Comp { item } if seen.insert(item) => todo.push(item),
                    _ => {}
                }
            }
        }
        false
    }

    /// Does a strict export fail when footage `item`, or its proxy, can't be read? It does for movies
    /// and vector pictures (`note_picture_failure`), not for stills.
    pub(crate) fn fails_unread(&self, item: effectcraft_project::ItemId) -> bool {
        let Some(ItemKind::Footage(f)) = self.project.item(item).map(|i| &i.kind) else { return false };
        [Some(f), self.proxy_for(item)].into_iter().flatten().any(|f| f.has_video && (f.kind == FootageKind::Video || crate::is_vector_footage(f)))
    }

    /// Is what `layer` draws bounded by its rectangle, and all it depends on in its key?
    pub(super) fn bounded(&self, layer: &Layer) -> bool {
        !layer.blend_mode.is_stencil() && self.local_composite(layer)
    }

    fn local_composite(&self, layer: &Layer) -> bool {
        !layer.is_3d()
            && !layer.switches.collapse
            && !reads_comp_scene(layer)
            && self.quality(layer) != Quality::Wireframe
            && (!layer.switches.adjustment || pointwise(layer))
    }

    /// A strict CPU job can already hold the trimmed, post-mask precomp
    /// that placement will draw. Only look in memory. A miss must not render
    /// the nested picture or change the cache's admission statistics.
    fn cached_shutter_source(&self, ctx: &EvalCtx, layer: &Layer, nested: &effectcraft_project::Comp) -> Option<std::sync::Arc<Buf>> {
        let cache = self.cache_to_keep()?;
        if self.job.is_none()
            || cache.gated()
            || !self.mb_on(ctx, layer)
            || layer.layer_styles().is_some()
            || cache::has_expression(&layer.props)
            || nested.layers.iter().any(|l| {
                !matches!(l.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text | LayerSource::Null) || cache::has_expression(&l.props)
            })
        {
            return None;
        }
        let (buf, files) = cache.kept(self.nested_content_key(ctx, layer)?, false)?;
        (files.is_empty() && files.is_complete() && !files.is_partial()).then_some(buf)
    }

    /// The canvas pixels `layer` may change at the context time.
    fn drawn_rect(&self, ctx: &EvalCtx<'a>, layer: &'a Layer, key: u64, rects: Option<&DrawnRects>, (w, h): (u32, u32)) -> Option<PxRect> {
        // (a comp may be shown at several scales, and a copy of one may have its layers' ids)
        let key = [ctx.comp_id.0, self.opts.scale.to_bits()].into_iter().fold(key, cache::derive);
        if let Some(r) = rects.and_then(|r| r.0.lock().unwrap_or_else(PoisonError::into_inner).get(&key).copied()) {
            return Some(r);
        }
        let nothing = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };
        // (not looked at any further, as when it is drawn: what it reads may be missing)
        if ctx.opacity(layer) as f32 <= 0.0 {
            return Some(nothing);
        }
        if self.paired_effect_motion(ctx, layer) {
            return None;
        }
        let dressed = styles::active(ctx, layer) || (layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)));
        let r = match layer.source {
            // A movie's or sequence's picture has the size its file gives it.
            LayerSource::Footage { .. } if cache::layer_key(ctx, layer, 1.0, false, false).is_none() => return None,
            // Drawn at its comp's size: placed as its picture is, without drawing that.
            LayerSource::Comp { item } if !dressed => {
                let nc = self.project.comp(item)?;
                if !nc.covers(ctx.nested_time(layer)) {
                    return Some(nothing);
                }
                // (a proxy, frame blending, Essential Properties: another picture than the comp's)
                let (_, _, _, scale) = self.precomp_source(ctx, layer)?;
                let (width, height) = crate::frame_size(nc.width, nc.height, scale);
                let full = Buf { img: Image { width, height, data: vec![] }, offset: [0.0; 2], scale };
                // Placement still sizes the shutter from the full precomp.
                // Only the landing at each of those times becomes smaller.
                let kept = self.cached_shutter_source(ctx, layer, nc);
                let buf = kept.as_deref().unwrap_or(&full);
                let r = crate::layers::land_rect(&self.placement(ctx, layer, buf), buf, w, h);
                if area(r) == 0 && self.must_read(item) {
                    return None;
                }
                r
            }
            // (not kept, it would be drawn for this alone)
            LayerSource::Comp { .. } if self.nested_content_key(ctx, layer).is_none() => return None,
            _ => match self.styled(ctx, layer, None) {
                None => nothing,
                Some(st) => {
                    let at = self.styled_placement(ctx, layer, &st);
                    crate::layers::styled_rect(layer, &st, &at, styles::blending(ctx, layer).knockout > 0, w, h)
                }
            },
        };
        if !self.stays_inside(ctx, layer, r) {
            return None;
        }
        if let Some(rects) = rects {
            let mut kept = rects.0.lock().unwrap_or_else(PoisonError::into_inner);
            if kept.len() >= MAX_RECTS {
                kept.clear();
            }
            kept.insert(key, r);
        }
        Some(r)
    }

    /// Limit CPU composition to a fixed output crop, keeping the original canvas
    /// coordinates for placement and sampling. Unlike damage, this has to hold
    /// even on the first frame, and across both times of a field render.
    pub fn clip_output(&mut self, comp: effectcraft_project::ItemId, rect: PxRect) -> bool {
        if self.opts.backend != crate::Backend::Cpu || self.opts.roi.is_some() || self.clip.is_some() || self.depth != 0 {
            return false;
        }
        let Some(comp) = self.project.comp(comp) else { return false };
        let (w, h) = crate::frame_size(comp.width, comp.height, self.opts.scale);
        if !rect.within(w, h) || area(rect) == 0 {
            return false;
        }
        // Inspect the whole stack without evaluating it. Stay away from external
        // reads, cross-layer sampling and adjustments that need their neighbours.
        let local = |l: &Layer| {
            let active = l.switches.effects && l.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled));
            // Only the adjustment band path consumes a clipped backdrop. It has
            // no halo, even for a finite kernel. Require an unconditional proof
            // across both fields, never a radius sampled at the first time.
            let effects_ok = if l.switches.adjustment { active && matches!(l.source, LayerSource::Solid { .. }) && pointwise(l) } else { !active };
            matches!(l.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text | LayerSource::Null)
                && effects_ok
                && l.track_matte.is_none()
                && !l.preserve_transparency
                // A plain stencil affects pixels outside its source, so it
                // still cannot bound damage. A fixed crop visits its entire
                // requested backdrop, including transparent shutter gaps.
                && self.local_composite(l)
                && (!l.blend_mode.is_stencil() || (!l.switches.adjustment && l.layer_styles().is_none()))
                && !cache::has_expression(&l.props)
        };
        if !comp.layers.iter().all(local) {
            return false;
        }
        self.clip = Some(rect);
        true
    }

    /// The pixels of `rect` of `comp`'s frame at `t`, as [`Renderer::comp_frame`] renders them.
    /// For a rectangle [`Renderer::damage`] gave.
    pub fn comp_region(&self, comp: effectcraft_project::ItemId, t: Tick, rect: PxRect) -> Image {
        Renderer { clip: Some(rect), ..*self }.comp_frame_cpu(comp, t)
    }

    /// The bytes of [`Self::comp_region`]'s image.
    pub fn comp_region_packed(&self, comp: effectcraft_project::ItemId, t: Tick, rect: PxRect, to: effectcraft_raster::Pack) -> Vec<u8> {
        Renderer { clip: Some(rect), ..*self }.comp_frame_cpu_packed(comp, t, to)
    }
}

/// Can the layer or a layer it hangs on move at all?
fn animated(ctx: &EvalCtx, layer: &Layer) -> bool {
    let mut l = Some(layer);
    for _ in 0..=ctx.comp.layers.len() {
        let Some(at) = l else { return false };
        let mut moves = false;
        at.props.visit_props(&mut |p| moves |= !p.keys.is_empty() || p.has_expression());
        if moves {
            return true;
        }
        l = at.parent.and_then(|p| ctx.comp.layer(p));
    }
    true
}

#[cfg(test)]
mod tests {
    use effectcraft_effects::{EffectCtx, Params};

    use super::*;

    #[test]
    fn split_damage_rejects_a_bridge_or_an_incomplete_list() {
        let left = PxRect { x0: 0, y0: 0, x1: 24, y1: 200 };
        let right = PxRect { x0: 1000, y0: 0, x1: 1024, y1: 200 };
        let full = crate::layers::join_rect(left, right);
        let bridge = PxRect { x0: 18, y0: 56, x1: 1002, y1: 58 };
        assert!(separate(full, &[left, right]).is_some());
        assert!(separate(full, &[left, right, bridge]).is_none());
        let mut crowded = vec![left; MAX_BOUNDS];
        crowded.push(right);
        assert!(separate(full, &crowded).is_none());
    }

    #[test]
    fn bands_reject_a_bridge_and_never_return_an_overflow_prefix() {
        let full = PxRect { x0: 0, y0: 0, x1: 512, y1: 512 };
        let row = |y| PxRect { y0: y, y1: y + 20, ..full };
        let mut rows = [row(300), row(100), row(0), row(200)];
        let clips = bands(full, &rows).unwrap();
        rows.sort_by_key(|r| r.y0);
        assert_eq!(clips, rows);
        assert!(bands(full, &[rows[0], rows[1], rows[2], rows[3], row(400)]).is_none());
        assert!(bands(full, &[rows[0], rows[1], rows[2], rows[3], full]).is_none());
    }

    /// An effect of the list gives a part of a picture what it gives that part of the whole.
    #[test]
    fn pointwise_effects_make_each_pixel_of_that_pixel_alone() {
        let mut img = Image::new(48, 40);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = |k: usize| ((i * k) % 256) as f32 / 255.0;
            let a = if i % 7 == 0 { v(5) } else { 1.0 };
            *p = [v(13) * a, v(31) * a, v(57) * a, a];
        }
        for id in POINTWISE {
            let spec = effectcraft_effects::find(id).unwrap_or_else(|| panic!("{id} is not an effect"));
            // (away from the defaults, which may do nothing)
            let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            for v in params.values.values_mut() {
                if let effectcraft_keyframe::Value::Scalar(s) = v {
                    *s = *s * 0.9 + 0.1;
                }
            }
            let run = |img: Image, offset: [f64; 2]| {
                let ctx = EffectCtx { params: &params, time: 0.5, layer_size: [48.0, 40.0], seed: 3, adjustment: true, env: Default::default() };
                effectcraft_effects::apply(spec, &ctx, Buf { img, offset, scale: 1.0 }).img
            };
            let part = run(img.crop(8, 10, 24, 16), [-8.0, -10.0]);
            let whole = run(img.clone(), [0.0; 2]);
            assert!(part == whole.crop(8, 10, 24, 16), "{id}");
            // Nor does it matter which pixels are beside it.
            let line = Image { width: 48 * 40, height: 1, data: img.data.iter().rev().copied().collect() };
            assert!(run(line, [5.0, 3.0]).data.iter().rev().eq(&whole.data), "{id} in another order");
        }
    }
}
