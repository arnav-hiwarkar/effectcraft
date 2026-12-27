//! Which frames of a comp show the same picture as another (a held pose, an end card, a slide),
//! so an export can render that picture once.
//!
//! [`Renderer::held_key`] folds in everything that can differ between two times of one
//! unchanged project: the animated values (keyframes and expression results), which layers are
//! on, the source times of footage and nested comps. The rest (static values, switches, sizes,
//! colour settings) is the same at every time, so it is left out: keys compare only between
//! frames of one job. Content that reads the clock in a way its values don't show folds the
//! exact time in, so such a frame equals no other.

use std::hash::Hash;

use effectcraft_keyframe::{Interp, Keyframe, Value};
use effectcraft_project::{AutoOrient, FootageKind, FrameBlend, GroupKind, ItemId, ItemKind, Layer, LayerSource, Node, PropGroup};
use effectcraft_time::Tick;

use super::across::{Across, FrameKeys};
use super::{KeyHasher, KeyState, hash_values, mask_motion_blur, per_character_expressions, reads_comp_scene, time_dependent};
use crate::Renderer;
use crate::eval::EvalCtx;

/// Layer visits before a comp is taken as moving (repeated precomps multiply).
const MAX_VISITS: usize = 20_000;
/// Nesting before a comp is taken as moving (the renderer's own limit is 16).
const MAX_DEPTH: usize = 16;
/// Frames before and after a frame that its shutter can reach: 720° of angle and 360° of phase.
const SHUTTER_REACH: i64 = 3;
/// Times per frame looked at for motion inside the shutter's reach.
const SHUTTER_STEPS: i64 = 8;

/// A whole shutter interval inside one constant part of Property::value_at.
/// Layer time is monotone in either direction. Use its actual endpoints
/// rather than inverting the stretch of a key (which can round differently).
fn constant_segment(keys: &[Keyframe], start: Tick, end: Tick) -> bool {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return true };
    if keys.iter().any(|k| k.muted) || keys.windows(2).any(|w| w[0].time >= w[1].time) {
        return false;
    }
    let (lo, hi) = (start.min(end), start.max(end));
    if keys.len() == 1 || hi <= first.time || lo >= last.time {
        return true;
    }
    let i = keys.partition_point(|k| k.time <= lo);
    i > 0 && keys[i - 1].out_interp == Interp::Hold && keys.get(i).is_some_and(|next| hi < next.time)
}

/// With fixed activity and properties, the remaining inputs to Walk::layer
/// must also be independent of time. In particular, a LUT may change on disk
/// during the walk even when its path is static.
pub(super) fn fixed_source(layer: &Layer, compare_previous: bool) -> bool {
    if !matches!(layer.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text | LayerSource::Null)
        || layer.auto_orient != AutoOrient::Off
        || time_dependent(layer, true)
        || per_character_expressions(layer)
    {
        return false;
    }
    if compare_previous {
        // layer_is_static checks two clipped layer keys at the same scale.
        // Exclude camera clips, mask shutter times and effect dependencies.
        return !layer.is_3d() && !mask_motion_blur(layer, true) && layer.effects().is_none_or(|fx| fx.children.is_empty());
    }
    !may_read_time(layer)
        && !layer.effects().is_some_and(|fx| {
            fx.groups().any(|g| g.enabled && matches!(&g.kind, GroupKind::Effect { effect } if !effectcraft_effects::lut_params(effect).is_empty()))
        })
}

impl Renderer<'_> {
    pub(super) fn key_uses_shutter(&self, comp: &effectcraft_project::Comp, blurred: bool) -> bool {
        self.opts.motion_blur && blurred && comp.layers.iter().any(|l| l.switches.motion_blur || mask_motion_blur(l, true))
    }

    /// A job-local key for a still solid cover and any still pointwise
    /// adjustments above it. Never use this key across projects or edits.
    /// The ordinary key still owns every other case, including external reads.
    pub fn covered_hold_key(&self, comp: ItemId, t: Tick) -> Option<u64> {
        if self.opts.backend != crate::Backend::Cpu
            || self.job.is_none()
            || self.depth != 0
            || self.opts.roi.is_some()
            || self.clip.is_some()
            || self.pipe.levels != Some(255.0)
            || self.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed))
            || self.project.item(comp)?.proxy.is_some()
        {
            return None;
        }
        let ctx = self.ctx(comp, self.project.comp(comp)?, t);
        let visible = self.visible_layers(&ctx);
        let size = crate::frame_size(ctx.comp.width, ctx.comp.height, self.opts.scale);
        let hidden = self.covered_below(&ctx, &visible, size);
        if hidden == 0 {
            return None;
        }
        // Do not erase dependencies through mattes, parents, expressions,
        // nonlocal effects or files, even if a later draw would hide them.
        if !ctx.comp.layers.iter().all(|l| {
            matches!(l.source, LayerSource::Solid { item } if self.project.item(item).is_some_and(|i| i.proxy.is_none() && matches!(i.kind, ItemKind::Solid(_))))
                && self.independent_2d(&ctx, l)
                && !l.switches.collapse
                && l.track_matte.is_none()
                && l.layer_styles().is_none()
                && l.masks().is_none_or(|m| m.children.is_empty())
                && !l.props.any_prop(&mut |p| p.has_expression())
                && l.effects().is_none_or(|fx| !fx.any_animated())
                && (crate::pipeline::local_blur_stack(l) || super::pointwise(l))
        }) {
            return None;
        }
        let cover = *visible.get(hidden)?;
        let mut key = KeyHasher::start();
        "static cover".hash(&mut key);
        let solo = ctx.comp.any_solo();
        for (index, layer) in ctx.comp.layers.iter().enumerate() {
            if !layer.is_active_at(t) || !self.includes_video(layer, solo) {
                continue;
            }
            if layer.props.any_animated() || !fixed_source(layer, false) || layer.switches.motion_blur {
                return None;
            }
            // The stack position, not just the ID, distinguishes two covers
            // even on a malformed project with duplicate layer IDs.
            index.hash(&mut key);
            if std::ptr::eq(layer, cover) {
                log::trace!(target: "effectcraft_cover", "cpu_hold job={:?} comp={} tick={} hidden={hidden}", self.job, comp.0, t.0);
                return Some(key.key());
            }
            if !layer.switches.adjustment || !super::pointwise(layer) {
                return None;
            }
        }
        None
    }

    /// A key of the picture `comp` shows at `t`: two times with the same key render the same
    /// pixels with this renderer's project and options. `None`: not known (render the frame).
    pub fn held_key(&self, comp: ItemId, t: Tick) -> Option<u64> {
        if self.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed)) {
            return None;
        }
        let ctx = self.ctx(comp, self.project.comp(comp)?, t);
        let mut h = KeyHasher::start();
        // Only a compositor that can actually use the accelerator distinguishes
        // resident effects from uploads. An idle device would hash the current and
        // preceding layer buffers again and split the first frame of a CPU hold.
        // Keep the separate across-edit and damage walks unchanged.
        let renderer = self.with_accel(self.active_accel());
        Walk::new(&renderer).comp(&mut h, &ctx, self.comp_motion_blur(&ctx), 0)?;
        Some(h.key())
    }
}

pub(super) struct Walk<'r, 'a> {
    r: &'r Renderer<'a>,
    visits: usize,
    between_frames: bool,
    /// The key also holds after an edit ([`Renderer::frame_key`]).
    across: Option<Across<'r>>,
}

impl<'r, 'a> Walk<'r, 'a> {
    pub fn new(r: &'r Renderer<'a>) -> Self {
        Walk { r, visits: MAX_VISITS, between_frames: false, across: None }
    }

    /// For keys that also hold after an edit ([`Renderer::frame_key`]).
    pub fn across(r: &'r Renderer<'a>, keys: &'r FrameKeys) -> Self {
        Walk { across: Some(Across::new(keys)), ..Walk::new(r) }
    }

    /// Whether what was walked depends on other times than the one it was walked at.
    pub fn other_times(&self) -> bool {
        self.across.as_ref().is_some_and(|a| a.other_times)
    }

    /// The picture depends on more than the values at `t`: no other time has its key. After an
    /// edit it may differ though nothing at `t` does.
    fn reads_times(&mut self, h: &mut impl KeyState, t: Tick) {
        t.0.hash(h);
        if let Some(a) = &mut self.across {
            a.other_times = true;
        }
    }

    /// For comparing a frame with one drawn some time ago. A file read now for both does not tell
    /// what the earlier one was made of, so a layer with a LUT file is not known.
    pub fn between_frames(r: &'r Renderer<'a>) -> Self {
        Walk { between_frames: true, ..Walk::new(r) }
    }

    /// What `layer` shows at the context time, with the layers its picture depends on (its
    /// parents, its matte, the layers its effects read and theirs). `None` when one of those shows
    /// more than its own values: a 3D one is seen through the camera, a blurred one at the
    /// shutter's times.
    pub fn alone(&mut self, ctx: &EvalCtx<'a>, layer: &'a Layer, blurred: bool) -> Option<u64> {
        let mut h = KeyHasher::start();
        let mut todo = vec![layer.id.0];
        let mut next = 0;
        while let Some(&id) = todo.get(next) {
            next += 1;
            id.hash(&mut h);
            let Some(l) = ctx.comp.layer(effectcraft_project::LayerId(id)) else { continue };
            let other = l.id != layer.id;
            let drawn = other && !matches!(l.source, LayerSource::Null);
            if (other && l.is_3d()) || (drawn && (reads_comp_scene(l) || (blurred && (l.switches.motion_blur || mask_motion_blur(l, true))))) {
                return None;
            }
            self.visits = self.visits.checked_sub(1)?;
            self.layer(&mut h, ctx, l, blurred, 0, true)?;
            let mut named: Vec<u64> = l.referenced_layers().iter().map(|id| id.0).collect();
            layer_refs(ctx, l, &l.props, &mut named);
            for id in named {
                if !todo.contains(&id) {
                    todo.push(id);
                }
            }
        }
        Some(h.key())
    }

    /// The comp at the context time. `blurred`: Enable Motion Blur is on here or in a comp around
    /// it. A comp with motion-blurred layers also shows the times around this one: unless nothing
    /// can move there, its picture is this time's alone.
    pub fn comp<H: KeyState>(&mut self, h: &mut H, ctx: &EvalCtx<'a>, blurred: bool, depth: usize) -> Option<()> {
        let now = self.layers::<H>(ctx, blurred, depth)?;
        now.hash(h);
        let blur = self.r.key_uses_shutter(ctx.comp, blurred);
        if blur && (depth > 0 || !self.still_around::<H>(ctx, now, blurred)?) {
            self.reads_times(h, ctx.time);
        }
        Some(())
    }

    /// A short hold between cuts can fit the actual Classic shutter even
    /// when the generic six-frame envelope contains several different shots.
    /// Keep the centre key only for the same immutable CPU export job.
    fn classic_hold(&self, ctx: &EvalCtx) -> bool {
        let r = self.r;
        if self.across.is_some()
            || self.between_frames
            || r.job.is_none()
            || r.opts.backend != crate::Backend::Cpu
            || r.accel.is_some()
            || r.depth != 0
            || r.collapse3d.is_some()
            || r.opts.view.is_some()
            || r.opts.camera.is_some()
            || !ctx.property_overrides.is_empty()
            || !ctx.media_overrides.is_empty()
            || ctx.comp.renderer != effectcraft_project::Renderer::Classic3D
            || !ctx.comp.shutter_angle.is_finite()
            || !ctx.comp.shutter_phase.is_finite()
            || r.project.item(ctx.comp_id).is_none_or(|item| item.proxy.is_some())
        {
            return false;
        }
        let Some((start, end)) = crate::three_d::compose::shutter_span(r, ctx) else { return false };
        ctx.comp.layers.iter().all(|l| {
            // Include inactive cameras, parents and hidden matte providers.
            // A layer can enter and leave entirely between two samples.
            let crosses = |cut| start < cut && cut <= end;
            if crosses(l.in_point)
                || crosses(l.out_point)
                || l.switches.adjustment
                || l.environment_background
                || l.layer_styles().is_some()
                || l.masks().is_some_and(|m| !m.children.is_empty())
                || l.effects().is_some_and(|fx| !fx.children.is_empty())
            {
                return false;
            }
            // A flat backdrop must not introduce an adaptive shutter grid.
            // Still prove its full interval below: even a hidden 2D layer
            // can parent a plane sampled away from the centre.
            if !l.is_3d() && (!r.independent_2d(ctx, l) || l.switches.motion_blur || l.switches.collapse || l.track_matte.is_some()) {
                return false;
            }
            if l.is_camera() || l.is_light() {
                if !matches!(l.auto_orient, AutoOrient::Off | AutoOrient::TowardsPointOfInterest) {
                    return false;
                }
            } else if !fixed_source(l, false) {
                return false;
            }
            if let LayerSource::Solid { item } = l.source
                && r.project.item(item).is_none_or(|i| i.proxy.is_some() || !matches!(i.kind, ItemKind::Solid(_)))
            {
                return false;
            }
            let (from, to) = (l.layer_time(start), l.layer_time(end));
            !l.props.any_prop(&mut |p| p.has_expression() || !constant_segment(&p.keys, from, to))
        })
    }

    /// Does nothing in the (outermost) comp move within its shutter's reach of the context time,
    /// where its layers show `now`? Between two keyframes a value that is the same at every step
    /// looked at is the same throughout; keyframes and layer ends inside the reach, expressions
    /// and nested comps (whose times the shutter reaches through their own mapping) count as
    /// moving.
    fn still_around<H: KeyState>(&mut self, ctx: &EvalCtx<'a>, now: H::Key, blurred: bool) -> Option<bool> {
        let frame = ctx.comp.frame_rate.frame_duration().0;
        let (from, to) = (Tick(ctx.time.0 - SHUTTER_REACH * frame), Tick(ctx.time.0 + SHUTTER_REACH * frame));
        let inside = |t: Tick| t >= from && t <= to;
        let (after, before) = ctx.comp.shutter_margin();
        if after.max(before).0 > SHUTTER_REACH * frame {
            return Some(false);
        }
        if self.classic_hold(ctx) {
            return Some(true);
        }
        // Even CPU jobs can have an accelerator attached. The first probe
        // then compares its layer key with one frame before the envelope.
        let compare_previous = self.r.accel.is_some() && self.r.cache.is_some();
        let earliest = if compare_previous { from - Tick(frame) } else { from };
        let mut fixed = ctx.property_overrides.is_empty() && ctx.media_overrides.is_empty();
        for l in &ctx.comp.layers {
            let mut moves = matches!(l.source, LayerSource::Comp { .. }) || inside(l.in_point) || inside(l.out_point);
            l.props.visit_props(&mut |p| {
                moves |= p.has_expression() || p.keys.iter().any(|k| inside(l.comp_time(k.time)));
                if fixed && !moves && !p.keys.is_empty() {
                    fixed = constant_segment(&p.keys, l.layer_time(earliest), l.layer_time(to));
                }
            });
            if moves {
                return Some(false);
            }
            fixed = fixed && fixed_source(l, compare_previous);
        }
        // The existing centre walk already hashed every input. Replaying it
        // 48 times can exhaust MAX_VISITS even on a completely static card.
        if fixed {
            return Some(true);
        }
        for i in 1..=SHUTTER_REACH * SHUTTER_STEPS {
            for d in [-i, i] {
                if self.layers::<H>(&ctx.at(Tick(ctx.time.0 + d * frame / SHUTTER_STEPS)), blurred, 0)? != now {
                    return Some(false);
                }
            }
        }
        Some(true)
    }

    /// What the comp's layers show at the context time, motion blur aside.
    fn layers<H: KeyState>(&mut self, ctx: &EvalCtx<'a>, blurred: bool, depth: usize) -> Option<H::Key> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut h = H::start();
        if let Some(a) = &self.across {
            // (layers that are off and that nothing looks at leave no trace: they may come, go and
            // change)
            a.keys.comp(ctx).hash(&mut h);
            let seen = seen_layers(ctx);
            for l in ctx.comp.layers.iter().filter(|l| seen.contains(&l.id.0)) {
                self.visits = self.visits.checked_sub(1)?;
                self.layer(&mut h, ctx, l, blurred, depth, true)?;
            }
            return Some(h.key());
        }
        let mut read = Vec::new();
        for l in &ctx.comp.layers {
            read.extend(l.referenced_layers().iter().map(|id| id.0));
            layer_refs(ctx, l, &l.props, &mut read);
        }
        for l in &ctx.comp.layers {
            self.visits = self.visits.checked_sub(1)?;
            self.layer(&mut h, ctx, l, blurred, depth, read.contains(&l.id.0))?;
        }
        Some(h.key())
    }

    fn layer<H: KeyState>(&mut self, h: &mut H, ctx: &EvalCtx<'a>, layer: &'a Layer, blurred: bool, depth: usize, read: bool) -> Option<()> {
        let on = layer.is_active_at(ctx.time);
        (on, read).hash(h);
        // Orients to its path: reads its positions around the time.
        if layer.auto_orient == AutoOrient::AlongPath {
            self.reads_times(h, ctx.time);
        }
        if let Some(a) = &mut self.across {
            a.keys.layer(ctx, layer).hash(h);
            a.other_times |= super::across::looks_elsewhere(layer);
        }
        // An expression sees other layers through its own value, and a child sees its parents'
        // transforms at any time; everything else of a layer that is off is not drawn, unless
        // another layer reads it (an effect's layer, a matte, a light's source).
        if !on && !read {
            if let Some(tr) = layer.transform() {
                hash_values(h, ctx, layer, tr);
            }
            return Some(());
        }
        // An expression that reads pixels renders them to give its value.
        if layer.props.any_prop(&mut |p| p.has_expression() && p.expr.as_ref().is_some_and(|e| e.text.contains("sampleImage"))) {
            return None;
        }
        hash_values(h, ctx, layer, &layer.props);
        // An accelerator draws a layer that was the same one frame earlier from the layer cache,
        // another way than one that was not.
        if self.r.accel.is_some() {
            self.r.layer_is_static(ctx, layer).hash(h);
        }
        // A LUT file edited on disk changes the picture.
        for g in layer.effects().iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
            let files = crate::reads::lut_files(ctx, layer, g);
            if self.between_frames && !files.is_empty() {
                return None;
            }
            files.hash(h);
        }
        if may_read_time(layer) || time_dependent(layer, true) || per_character_expressions(layer) {
            layer.layer_time(ctx.time).0.hash(h);
            self.reads_times(h, ctx.time);
        }
        if let (Some(a), Some(item)) = (&self.across, layer.source.item()) {
            a.keys.item(self.r.project, ctx.media_item(layer, item)).hash(h);
        }
        match &layer.source {
            LayerSource::Solid { .. }
            | LayerSource::Text
            | LayerSource::Shape
            | LayerSource::Null
            | LayerSource::Camera
            | LayerSource::Light { .. }
            | LayerSource::Primitive { .. } => {}
            // (an animation clip plays on the layer's time)
            LayerSource::Model { .. } => self.reads_times(h, layer.layer_time(ctx.time)),
            LayerSource::Footage { item } => {
                let it = self.r.project.item(ctx.media_item(layer, *item))?;
                let ItemKind::Footage(f) = &it.kind else { return None };
                let still = matches!(f.kind, FootageKind::Still | FootageKind::Data) && it.proxy.is_none();
                if f.has_video && !still {
                    ctx.source_time(layer).0.hash(h);
                    // Frame blending looks at the times around, and analyses are kept by frame.
                    if crate::frames::frame_blend_mode(ctx, layer) != FrameBlend::Off {
                        self.reads_times(h, ctx.time);
                    } else if layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)) {
                        ctx.time.0.hash(h);
                    }
                }
            }
            LayerSource::Comp { item } => {
                let t = ctx.nested_time(layer);
                let comp = self.r.project.comp(*item)?;
                comp.covers(t).hash(h);
                if self.r.comp_contains(*item, ctx.comp_id) || !comp.covers(t) {
                    return Some(());
                }
                // A proxy stands in for the comp, frame blending mixes its frames, and Essential
                // Properties change what is inside: none of that is looked into.
                if self.r.project.item(*item)?.proxy.is_some()
                    || crate::frames::frame_blend_mode(ctx, layer) != FrameBlend::Off
                    || crate::fx_host::has_essential_overrides(layer)
                {
                    t.0.hash(h);
                    self.reads_times(h, ctx.time);
                    return Some(());
                }
                // Collapsed, its layers are blurred by the outermost comp's shutter.
                if layer.switches.collapse && (blurred || comp.enable_motion_blur) {
                    self.reads_times(h, ctx.time);
                }
                self.comp(h, &self.r.ctx(*item, comp, t), blurred || comp.enable_motion_blur, depth + 1)?;
            }
        }
        Some(())
    }
}

/// The layers of the comp a picture at the context time can depend on: the ones that are on, and
/// what they and those look at (parents, mattes, layers picked in effects). Cameras and lights
/// count throughout: a comp that has any is drawn another way.
fn seen_layers(ctx: &EvalCtx) -> std::collections::HashSet<u64> {
    let mut todo: Vec<&Layer> = ctx.comp.layers.iter().filter(|l| l.is_active_at(ctx.time) || l.is_camera() || l.is_light()).collect();
    let mut seen: std::collections::HashSet<u64> = todo.iter().map(|l| l.id.0).collect();
    while let Some(l) = todo.pop() {
        let mut read: Vec<u64> = l.referenced_layers().iter().map(|id| id.0).collect();
        layer_refs(ctx, l, &l.props, &mut read);
        todo.extend(read.into_iter().filter(|id| seen.insert(*id)).filter_map(|id| ctx.comp.layer(effectcraft_project::LayerId(id))));
    }
    seen
}

/// Has the layer an effect that may read the time without its values saying so: another plug-in's,
/// or a paint stroke that clones from another time?
pub(super) fn may_read_time(layer: &Layer) -> bool {
    let foreign = |g: &PropGroup| matches!(&g.kind, GroupKind::Effect { effect } if !effect.starts_with("ec."));
    layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled && (foreign(g) || effectcraft_effects::paint::is_paint(g))))
}

/// The layers `g`'s animated layer pickers choose at the context time.
fn layer_refs(ctx: &EvalCtx, layer: &Layer, g: &PropGroup, out: &mut Vec<u64>) {
    for c in &g.children {
        match c {
            Node::Prop(p) if matches!(p.value, Value::Layer(_)) => out.extend(ctx.value(layer, p).as_layer()),
            Node::Prop(_) => {}
            Node::Group(sub) => layer_refs(ctx, layer, sub, out),
        }
    }
}
