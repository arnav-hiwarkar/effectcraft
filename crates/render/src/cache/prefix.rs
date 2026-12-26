//! Prepare invariant layer inputs and adjusted backgrounds before CPU workers fan out.
//! The ordinary layer key still names the final picture. Only a miss needs this intermediate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use effectcraft_effects::Buf;
use effectcraft_keyframe::Value;
use effectcraft_project::{Comp, GroupKind, ItemId, ItemKind, Layer, LayerSource, Node, PropGroup, Quality, Solid};
use effectcraft_time::Tick;

use super::{CachedPixels, derive, input_key, layer_key, time_dependent};
use crate::reads::ReadLog;
use crate::{Backend, EvalCtx, Renderer};

mod backdrop;

/// One attempt per job, including failed admission and eviction. Other batches never
/// wait on a render that might itself need their worker threads.
#[derive(Default)]
pub struct EffectPlan {
    masked_only: bool,
    started: AtomicBool,
    backdrop: OnceLock<backdrop::Backdrop>,
    prepared: OnceLock<Vec<Prefix>>,
}

impl EffectPlan {
    /// Automatic CPU export policy. Eliminate unrelated compositions
    /// before creating a plan. The bounded property proof still runs
    /// against the actual layer when the first batch arrives.
    pub fn masked_blurs(comp: &Comp) -> Option<Self> {
        (comp.layers.len() <= 256 && comp.layers.iter().any(masked_blur_candidate))
            .then(|| Self { masked_only: true, ..Self::default() })
    }
}

fn masked_blur_candidate(layer: &Layer) -> bool {
    matches!(layer.source, LayerSource::Solid { .. })
        && layer.props.children.len() <= 32
        && layer.switches.effects
        && !layer.switches.adjustment
        && !layer.switches.collapse
        && layer.masks().is_some_and(|m| !m.children.is_empty())
        && layer.effects().is_some_and(|fx| {
            (1..=16).contains(&fx.children.len())
                && fx.groups().all(|g| {
                    g.enabled && matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox"))
                })
        })
}

struct Prefix {
    artifact: Artifact,
    layer: Weak<Layer>,
    solid: Option<Solid>,
    trimmed: bool,
    first: usize,
}

struct Artifact {
    job: u64,
    comp: ItemId,
    snapshot: Weak<Comp>,
    scale: u64,
    draft: bool,
    motion_blur: bool,
    pipe: crate::color::Pipe,
    key: u64,
    // The cache alone owns the pixels. Also verify the object on hits so a key
    // collision or a replacement after eviction cannot supply another picture.
    pixels: PlannedPixels,
}

enum PlannedPixels {
    Float(Weak<Buf>),
    Packed(Weak<Vec<[u8; 4]>>),
}

const MAX_BYTES: usize = 160 << 20;
const MAX_ATTEMPTS: usize = 2;
// Do not start another speculative draw after this much planning. An in-flight
// effect still runs to completion and its usable result can be retained.
const PLAN_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);

// Bound the structural proof before computing keys. Never evaluate an expression to
// decide whether to hoist it. The only allowed dynamic parameters are in the tail
// or a solid's placement, applied after effects.
fn properties(g: &PropGroup, depth: usize, left: &mut usize) -> Option<bool> {
    if depth > 12 {
        return None;
    }
    *left = left.checked_sub(g.children.len())?;
    let mut animated = false;
    for node in &g.children {
        match node {
            Node::Group(child) => animated |= properties(child, depth + 1, left)?,
            Node::Prop(p) => {
                if p.expr.is_some() || p.keys.len() > 256 {
                    return None;
                }
                for value in std::iter::once(&p.value).chain(p.keys.iter().map(|k| &k.value)) {
                    let units = match value {
                        Value::Layer(_) => return None,
                        Value::Path(path) => path.vertices.len().max(path.in_tangents.len()).max(path.out_tangents.len()).max(path.feather.len()),
                        Value::Gradient(g) => g.colors.len().max(g.opacities.len()),
                        Value::Text(doc) if doc.runs.is_empty() && doc.paragraphs.is_empty() && doc.variations.is_empty() => doc.text.len(),
                        Value::Text(_) => return None,
                        Value::Str(s) => s.len(),
                        _ => 1,
                    };
                    *left = left.checked_sub(units)?;
                }
                animated |= !p.keys.is_empty();
            }
        }
    }
    Some(animated)
}

// Unknown operators decline. Known cheap operators can participate without
// justifying a speculative draw on their own.
fn cost_driver(effect: &str) -> Option<Option<&'static str>> {
    Some(match effect {
        "ec.blur.gaussian" => Some("blurriness"),
        "ec.blur.fastbox" | "ec.blur.unsharp" | "ec.stylize.glow" => Some("radius"),
        "ec.blur.directional" => Some("length"),
        "ec.blur.radial" => Some("amount"),
        "ec.perspective.dropshadow" => Some("softness"),
        "ec.color.tint"
        | "ec.color.brightnesscontrast"
        | "ec.color.huesaturation"
        | "ec.color.exposure"
        | "ec.color.levels"
        | "ec.channel.invert"
        | "ec.transition.linearwipe"
        | "ec.transition.radialwipe"
        | "ec.transition.venetian"
        | "ec.noise.noise" => None,
        _ => return None,
    })
}

enum Preparation {
    Before(usize),
    Finished,
}

/// A closed set of pure image operations. Cover vs align is selected from the
/// *whole* stack even for a partial input. In particular Fill can change this
/// decision with its feather or invert parameters, and CC Composite needs the
/// original. Neither can be admitted even after the split.
fn split(layer: &Layer, masked_only: bool) -> Option<Preparation> {
    if layer.props.children.len() > 32 || !layer.switches.effects || layer.switches.adjustment || layer.switches.collapse {
        return None;
    }
    let fx = layer.effects()?;
    if !(1..=16).contains(&fx.children.len()) || fx.props().next().is_some() {
        return None;
    }
    // Only a masked solid can contribute reusable work before one
    // animated effect or under placement blur. Avoid walking unrelated
    // text, shape and unmasked solid properties during export startup.
    if (fx.children.len() == 1 || layer.switches.motion_blur)
        && (!matches!(layer.source, LayerSource::Solid { .. }) || layer.masks().is_none_or(|m| m.children.is_empty()))
    {
        return None;
    }
    let mut left = 512;
    for node in &layer.props.children {
        let Node::Group(group) = node else { return None };
        if std::ptr::eq(group, fx) {
            continue;
        }
        let placed_later = group.match_id == "transform" && matches!(layer.source, LayerSource::Solid { .. });
        if properties(group, 0, &mut left)? && !placed_later {
            return None;
        }
    }
    if time_dependent(layer, false) {
        return None;
    }
    // A solid's placement is evaluated after its mask and local blurs.
    // The property walk above rejects any animated mask, including an
    // excursion between two identical frame samples.
    let mut masked_blur = matches!(layer.source, LayerSource::Solid { .. })
        && layer.layer_styles().is_none()
        && layer.masks().is_some_and(|masks| {
            masks.groups().any(|g| {
                g.enabled
                    && matches!(g.kind, GroupKind::Mask { mode: effectcraft_project::MaskMode::Add, inverted: false, .. })
                    && g.get("path").is_some_and(|p| matches!(&p.value, Value::Path(path) if path.closed))
            })
        });
    let mut first = None;
    let mut costly = false;
    for (i, g) in fx.groups().enumerate() {
        let GroupKind::Effect { effect } = &g.kind else { return None };
        if !g.enabled {
            return None;
        }
        masked_blur &= matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox");
        let cost_driver = cost_driver(effect)?;
        if properties(g, 0, &mut left)? || effectcraft_effects::is_time_dependent(effect) {
            first.get_or_insert(i);
        }
        if first.is_none()
            && let Some(driver) = cost_driver
        {
            costly |= matches!(g.get(driver)?.value, Value::Scalar(v) if v.is_finite() && v >= 1.0);
        }
    }
    if (masked_only || layer.switches.motion_blur) && !masked_blur {
        return None;
    }
    match first {
        // A static mask alone is worth sharing when the first radius animates.
        Some(i) if costly || (i == 0 && masked_blur) => Some(Preparation::Before(i)),
        // The contents are identical but their transforms can differ. A
        // parallel cold batch would otherwise race to populate the same key.
        None if masked_blur && costly && layer.transform().is_some_and(|tr| tr.any_animated()) => Some(Preparation::Finished),
        _ => None,
    }
}

impl Renderer<'_> {
    fn prefix_available(&self) -> bool {
        self.job.is_some()
            && self.opts.backend == Backend::Cpu
            && self.depth == 0
            && self.clip.is_none()
            && self.part.is_none()
            && self.opts.roi.is_none()
            && self.paired_effect_source.is_none()
            && self.profile.is_none()
            && !self.partial.is_some_and(|p| p.load(Ordering::Relaxed))
            && self.cache_to_keep().is_some_and(|cache| !cache.gated())
    }

    /// Plan from actual distinct demands after hold elimination. Only the first
    /// multi-frame batch pays for preparation. A skipped job draws nothing here.
    pub fn prepare_effects(&self, comp: ItemId, times: &[Tick]) {
        let Some(plan) = self.effect_plan else { return };
        let [a, rest @ ..] = times else { return };
        let Some(b) = rest.iter().take(7).find(|&t| t != a) else { return };
        if plan.started.load(Ordering::Relaxed) || !self.prefix_available() || plan.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let started = web_time::Instant::now();
        let (Some(snapshot), Some(cache)) = (self.project.comp_arc(comp), self.cache) else { return };
        if snapshot.layers.len() > 256 {
            return;
        }
        let budget = cache.budget();
        let mut room = MAX_BYTES.min(budget / 4).min(budget.saturating_sub(cache.stats().bytes));
        let (w, h) = crate::frame_size(snapshot.width, snapshot.height, self.opts.scale);
        // The masked-only plan never renders a canvas or a text/shape
        // source. Its solid and completed buffer have separate size gates.
        let estimate = (w as usize).saturating_mul(h as usize).saturating_mul(size_of::<effectcraft_raster::Px>());
        let masked_only = plan.masked_only || estimate > room;
        let Some(ctx) = self.eval_ctx(comp, *a) else { return };
        let next = ctx.at(*b);
        let mut prepared = Vec::new();
        let visible = self.visible_layers(&ctx);
        let mut attempts = 0;
        if !masked_only
            && let Some(end) = self.backdrop_end(&ctx, &next, &visible, room)
        {
            attempts += 1;
            if let Some(backdrop) = self.prepare_backdrop(&ctx, &snapshot, &visible[..end], &mut room) {
                let _ = plan.backdrop.set(backdrop);
            }
        }
        // A hidden track matte is absent from visible_layers but its
        // consumer still calls layer_buf. Only follow direct references,
        // never add providers to the backdrop or evaluate fill expressions.
        let mut candidates = visible;
        let shown = candidates.len();
        for i in 0..shown {
            let fill = candidates[i];
            if !fill.is_3d()
                && fill.is_active_at(*b)
                && let Some((provider, _)) = self.track_matte(&ctx, fill)
                && provider.is_active_at(*a)
                && masked_blur_candidate(provider)
                && !candidates.iter().any(|&other| std::ptr::eq(other, provider))
            {
                candidates.push(provider);
            }
        }
        for (i, layer) in candidates.into_iter().enumerate() {
            if attempts == MAX_ATTEMPTS || room == 0 || started.elapsed() >= PLAN_WINDOW {
                break;
            }
            if !matches!(layer.source, LayerSource::Solid { .. } | LayerSource::Text | LayerSource::Shape)
                || !layer.is_active_at(*b)
                || self.quality(layer) == Quality::Wireframe
                || !self.independent_2d(&ctx, layer)
            {
                continue;
            }
            let masked_only = masked_only || room < estimate || i >= shown;
            if masked_only && !masked_blur_candidate(layer) {
                continue;
            }
            let Some(work) = split(layer, masked_only) else { continue };
            if ctx.opacity(layer) <= 0.0
                || next.opacity(layer) <= 0.0
                || (matches!(layer.source, LayerSource::Text) && !crate::text::plain_bundled_text(&ctx, layer))
            {
                continue;
            }
            if !self.prefix_available() {
                break;
            }
            attempts += 1;
            if let Some(prefix) = self.prepare_prefix(&ctx, times, layer, work, &snapshot, &mut room) {
                prepared.push(prefix);
            }
        }
        let _ = plan.prepared.set(prepared);
    }

    fn prepare_prefix(&self, ctx: &EvalCtx, times: &[Tick], layer: &Layer, work: Preparation, snapshot: &Arc<Comp>, room: &mut usize) -> Option<Prefix> {
        let job = self.job?;
        let cache = self.cache?;
        let owner = snapshot.layers.as_arcs().iter().find(|l| std::ptr::eq(Arc::as_ptr(l), layer))?;
        let solid = if let LayerSource::Solid { item } = layer.source {
            let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
            let (_, w, h) = crate::pipeline::solid_size(s.width, s.height, self.opts.scale);
            if (w as usize).saturating_mul(h as usize).saturating_mul(size_of::<effectcraft_raster::Px>()) > *room {
                return None;
            }
            Some(s.clone())
        } else {
            None
        };
        let scale = self.raster_scale(ctx, layer);
        let draft = self.opts.draft;
        // Equal final keys already share the entire layer. This comparison only
        // predicts demand. The static proof above holds even between these times.
        let blur = self.mb_on(ctx, layer);
        let final_key = |at: &EvalCtx| self.content_key(at, layer, layer_key(at, layer, scale, draft, blur));
        let Preparation::Before(first) = work else {
            // No intermediate or per-worker clone. Publish exactly the
            // ordinary content key, with normal read accounting and eviction.
            let key = final_key(ctx)?;
            let next = times.iter().take(8).find(|&&time| time != ctx.time)?;
            if final_key(&ctx.at(*next))? == key && !cache.settled(key) {
                self.warm_masked_blur(ctx, layer, key, room);
            }
            return None;
        };
        // A held radius or a buffer from the previous batch can occupy
        // the first two slots. Require two distinct *missing* layer keys,
        // examining only a bounded prefix of actual output demands.
        let mut missing = times.iter().take(8).filter_map(|&time| {
            let at = ctx.at(time);
            if !layer.is_active_at(time) || at.opacity(layer) <= 0.0 {
                return None;
            }
            final_key(&at).filter(|&key| !cache.holds(key))
        });
        let a = missing.next()?;
        missing.find(|&key| key != a)?;
        let input = self.content_key(ctx, layer, input_key(ctx, layer, scale, draft, blur, first))?;
        // The normal input key omits the tail, but the tail determines whether the
        // source is covered. Include its policy in our separate job namespace.
        let align = layer
            .effects()?
            .groups()
            .all(|g| matches!(&g.kind, GroupKind::Effect { effect } if effectcraft_effects::find(effect).is_some_and(|s| s.skips_cover())));
        // Match content_buf_timed: trim after the mask, before the first
        // filter. Trimming the already filtered result could change edge taps
        // and grid phase. Workers only clone this compact intermediate.
        let trim = align && self.trims(ctx, layer);
        let policy = u64::from(align) | (u64::from(trim) << 1);
        let key = derive(derive(input, 0x7072_6566_6978_0000 | policy), job);
        let artifact = self.make_artifact(ctx, snapshot, key, room, false, |r| {
            let source = Renderer { compact: trim.then_some((ctx.comp_id, layer.id)), ..*r };
            source.layer_input(&source.with_reads(ctx), layer, first)
        })?;
        Some(Prefix { artifact, layer: Arc::downgrade(owner), solid, trimmed: trim, first })
    }

    /// Prepare a finished masked solid once. Allow the ordinary disk
    /// lookup first. Hold publication until the padded allocation is known.
    fn warm_masked_blur(&self, ctx: &EvalCtx, layer: &Layer, key: u64, room: &mut usize) {
        if self.cached(Some(key)).is_some() {
            return;
        }
        let (buf, files) = self.recorded(Some(key), |r| Renderer { cache: None, effect_plan: None, ..*r }.content_buf(ctx, layer));
        let Some(buf) = buf else { return };
        let bytes = buf.img.data.capacity().saturating_mul(size_of::<effectcraft_raster::Px>());
        if bytes > *room || !files.is_empty() || !files.is_complete() || files.is_unkeyed() || files.is_partial() || !self.prefix_available() {
            return;
        }
        let Some(cache) = self.cache else { return };
        let budget = cache.budget();
        if bytes <= budget / 4 && bytes <= budget.saturating_sub(cache.stats().bytes) {
            self.keep(Some(key), buf, &files);
            *room -= bytes;
        }
    }

    fn make_artifact(
        &self,
        ctx: &EvalCtx,
        snapshot: &Arc<Comp>,
        key: u64,
        room: &mut usize,
        compact: bool,
        draw: impl FnOnce(&Renderer<'_>) -> Option<Arc<Buf>>,
    ) -> Option<Artifact> {
        let job = self.job?;
        let cache = self.cache?;
        let started = web_time::Instant::now();
        let log = cache.drop_generation().map_or_else(ReadLog::new, ReadLog::starting_at);
        let buf = draw(&Renderer { cache: None, effect_plan: None, reads: Some(&log), ..*self })?;
        let files = log.into_files();
        if !files.is_empty() || !files.is_complete() || files.is_unkeyed() || files.is_partial() || !self.prefix_available() {
            return None;
        }
        // Only a completed canvas can use bytes. Intermediate effect inputs
        // have offsets and may be read at full precision by a later effect.
        let (storage, pixels, bytes) = if compact && self.pipe.levels == Some(255.0) && let Some(px) = crate::canvas::exact_bytes(&buf.img) {
            let bytes = px.capacity().checked_mul(size_of::<[u8; 4]>())?;
            let px = Arc::new(px);
            let weak = PlannedPixels::Packed(Arc::downgrade(&px));
            (CachedPixels::Backdrop(px), weak, bytes)
        } else {
            let bytes = buf.img.data.capacity().checked_mul(size_of::<effectcraft_raster::Px>())?;
            let weak = PlannedPixels::Float(Arc::downgrade(&buf));
            (CachedPixels::Layer(buf), weak, bytes)
        };
        let budget = cache.budget();
        if bytes > *room || bytes > budget / 4 || bytes > budget.saturating_sub(cache.stats().bytes) {
            return None;
        }
        if cache.insert_pixels(key, storage, &self.unkeyed(&files), Some(started.elapsed())).is_some() || cache.kept_pixels(key, false).is_none() {
            return None;
        }
        *room -= bytes;
        Some(Artifact {
            job,
            comp: ctx.comp_id,
            snapshot: Arc::downgrade(snapshot),
            scale: self.opts.scale.to_bits(),
            draft: self.opts.draft,
            motion_blur: self.opts.motion_blur,
            pipe: self.pipe,
            key,
            pixels,
        })
    }

    fn artifact(&self, ctx: &EvalCtx, p: &Artifact) -> Option<CachedPixels> {
        if self.job != Some(p.job)
            || ctx.comp_id != p.comp
            || !std::ptr::eq(p.snapshot.as_ptr(), ctx.comp)
            || !std::ptr::eq(self.project, ctx.project)
            || self.opts.scale.to_bits() != p.scale
            || self.opts.draft != p.draft
            || self.opts.motion_blur != p.motion_blur
            || self.pipe != p.pipe
            || !self.prefix_available()
        {
            return None;
        }
        let (pixels, _) = self.cache?.kept_pixels(p.key, true)?;
        let same = match (&p.pixels, &pixels) {
            (PlannedPixels::Float(old), CachedPixels::Layer(buf)) => std::ptr::eq(old.as_ptr(), Arc::as_ptr(buf)),
            (PlannedPixels::Packed(old), CachedPixels::Backdrop(px)) => std::ptr::eq(old.as_ptr(), Arc::as_ptr(px)),
            _ => false,
        };
        same.then_some(pixels)
    }

    pub(crate) fn planned_input(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(Arc<Buf>, usize)> {
        let prefixes = self.effect_plan?.prepared.get()?;
        let p = prefixes.iter().find(|p| std::ptr::eq(p.layer.as_ptr(), layer))?;
        if !self.independent_2d(ctx, layer) {
            return None;
        }
        // Solids live outside the copy-on-write composition snapshot.
        if let LayerSource::Solid { item } = layer.source {
            let ItemKind::Solid(s) = &self.project.item(item)?.kind else { return None };
            if p.solid.as_ref() != Some(s) {
                return None;
            }
        }
        // The prepared solid covers the entire masked source. A later
        // destination clip changes only placement, never its local filters.
        // Keep the clip on the caller that draws the finished layer.
        let clip = if p.trimmed && p.solid.is_some() { None } else { self.clip };
        let lookup = Renderer { clip, ..*self };
        let CachedPixels::Layer(buf) = lookup.artifact(ctx, &p.artifact)? else { return None };
        Some((buf, p.first))
    }
}

#[cfg(test)]
mod tests;
