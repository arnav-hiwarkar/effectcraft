//! Job-local proofs about opaque CPU canvas pixels, before packing or encoding.
//! Missing proof means render. Never use the closure hash as evidence of equality.

#[cfg(not(target_arch = "wasm32"))]
mod exposure;
pub mod saliency;
pub(crate) mod still;
mod visibility;
#[cfg(test)]
pub(crate) mod visibility_tests;

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_color::BlendMode;
use effectcraft_project::render_queue::{Channels, EffectsMode, FieldRender, FrameSample, RenderQuality};
use effectcraft_project::{
    AutoOrient, BitDepth, Comp, FrameBlend, GroupKind, ItemKind, Layer, LayerId, LayerSource, PropGroup, Property, Quality, Renderer, Sampling, TrackMatte, Value,
};
use effectcraft_raster::{Image, WarpOpts, warp::Warp};
use effectcraft_render::{
    EvalCtx,
    cache::Damage,
    color::{Pipe, PxRect},
    disk_cache::Hash128,
};
use effectcraft_time::Tick;

use crate::{Job, plan::ExportPlan};

pub(crate) const MAX_FRAMES: u64 = 64;
pub(crate) const MAX_LAYERS: usize = 16;
const MAX_EFFECTS: usize = 8;
const MAX_KEYS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Identical,
    /// Reference to destination, in whole canvas pixels. The linear part is identity.
    Affine {
        dx: i32,
        dy: i32,
    },
    /// Maximum absolute normalized RGB difference from the reference support.
    /// Advisory only, even for a zero error budget.
    Bounded {
        epsilon: f64,
    },
}

/// A proof for every output index in the half-open interval, relative to one
/// complete reference picture from the same immutable job.
#[derive(Debug)]
pub struct Certificate<'a> {
    kind: Kind,
    reference: u64,
    valid_frames: &'a Range<u64>,
    destination: PxRect,
    support: PxRect,
    closure: u128,
    stop: Option<&'a AtomicBool>,
}

impl Certificate<'_> {
    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn reference(&self) -> u64 {
        self.reference
    }

    pub fn valid_frames(&self) -> Range<u64> {
        self.valid_frames.clone()
    }

    pub fn destination(&self) -> PxRect {
        self.destination
    }

    /// The exact comparison footprint, including for an advisory result.
    pub fn support(&self) -> PxRect {
        self.support
    }

    /// Lookup hint scoped to this job, canvas, sampled interval and tile.
    pub fn closure(&self) -> u128 {
        self.closure
    }

    /// Only this operation grants a pixel copy. The caller must still own a
    /// successful, immutable picture at the specified reference index.
    pub fn exact_source(&self, frame: u64) -> Option<PxRect> {
        match self.kind {
            Kind::Identical | Kind::Affine { .. } if self.valid_frames.contains(&frame) && !cancelled(self.stop) => Some(self.support),
            _ => None,
        }
    }
}

fn cancelled(stop: Option<&AtomicBool>) -> bool {
    stop.is_some_and(|s| s.load(Ordering::Relaxed))
}

fn inside(r: PxRect, outer: PxRect) -> bool {
    r.x0 < r.x1 && r.y0 < r.y1 && outer.x0 <= r.x0 && outer.y0 <= r.y0 && r.x1 <= outer.x1 && r.y1 <= outer.y1
}

fn intersects(a: PxRect, b: PxRect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

fn union(a: PxRect, b: PxRect) -> PxRect {
    PxRect { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1) }
}

/// Propagate canvas damage through a downstream operation of known pixel radius.
/// Unknown/global support, malformed rectangles and overflow require a full draw.
/// Clamping damage to the canvas does not permit clipping a certificate's support.
pub fn widen_damage(damage: Damage, size: (u32, u32), radius: Option<u32>) -> Damage {
    let canvas = PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
    let Some(n) = radius.filter(|_| size.0 > 0 && size.1 > 0) else { return Damage::Whole };
    let Damage::Rect(r) = damage else { return damage };
    let (Some(right), Some(bottom)) = (r.x1.checked_add(n), r.y1.checked_add(n)) else { return Damage::Whole };
    if !inside(r, canvas) {
        return Damage::Whole;
    }
    let grown = PxRect { x0: r.x0.saturating_sub(n), y0: r.y0.saturating_sub(n), x1: right.min(size.0), y1: bottom.min(size.1) };
    if grown == canvas { Damage::Whole } else { Damage::Rect(grown) }
}

struct Plane {
    before: PxRect,
    /// Union bound over all target samples. A moving occluder can veto tiles
    /// anywhere in this box, even if it jumped over them between frames.
    swept: PxRect,
    fixed_destination: bool,
    /// Any change is advisory, independently of the numeric error bound.
    changed_tint: Option<f64>,
}

/// Prepared once per reference and short interval. No project clone, pixel
/// buffers, file reads, cache probes or allocation proportional to the timeline.
pub struct Certifier<'a> {
    stop: Option<&'a AtomicBool>,
    reference: u64,
    valid_frames: Range<u64>,
    canvas: PxRect,
    planes: Vec<Plane>,
    hash: Hash128,
}

impl<'a> Certifier<'a> {
    /// Use a singleton range for independent motion, or a longer range for a hold.
    /// An unsupported layer invalidates the entire walk, including damage.
    pub fn new(job: &'a Job<'_>, reference: u64, valid_frames: Range<u64>) -> Option<Self> {
        let comp = job.project.comp(job.comp)?;
        Self::prepare(job, comp, native_plan(job, comp)?, reference, valid_frames)
    }

    fn prepare(job: &'a Job<'_>, comp: &Comp, plan: ExportPlan<'_>, reference: u64, valid_frames: Range<u64>) -> Option<Self> {
        let count = valid_frames.end.checked_sub(valid_frames.start)?;
        if !(1..=MAX_FRAMES).contains(&count) {
            return None;
        }
        let size = (comp.width, comp.height);
        let canvas = PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        let mut hash = Hash128::default();
        hash.write(b"opaque-canvas-v1");
        hash.write_u64(Pipe::of(&job.project.settings).key());
        for n in [job.comp.0, reference, valid_frames.start, valid_frames.end, comp.layers.len() as u64] {
            hash.write_u64(n);
        }
        hash_rect(&mut hash, canvas);
        let sample = |index| match plan.sample(index)? {
            FrameSample::Progressive(t) if t >= Tick::ZERO && t < comp.duration => Some(t),
            _ => None,
        };
        let before = sample(reference)?;
        hash.write_u64(before.0 as u64);
        let mut times = Vec::new();
        times.try_reserve_exact(count as usize).ok()?;
        for index in valid_frames.clone() {
            if cancelled(job.options.stop) {
                return None;
            }
            let t = sample(index)?;
            hash.write_u64(t.0 as u64);
            times.push(t);
        }
        let mut planes = Vec::new();
        planes.try_reserve_exact(comp.layers.len()).ok()?;
        for (i, layer) in comp.layers.iter().enumerate() {
            if cancelled(job.options.stop) || comp.layers.iter().take(i).any(|other| other.id == layer.id) {
                return None;
            }
            let source = Source::read(job, layer, &mut hash)?;
            // Even a trimmed AV layer can solo out the entire visible stack.
            // Only prune after checking IDs, switches, dependencies and schema.
            if !layer.is_active_at(before) {
                if !layer.effects()?.children.is_empty() || times.iter().any(|&t| layer.is_active_at(t)) {
                    return None;
                }
                hash.write(b"inactive");
                continue;
            }
            let at = |t, h: &mut Hash128| source.sample(&EvalCtx::new(job.project, job.comp, comp, t), canvas, h);
            let (old, amount) = at(before, &mut hash)?;
            let mut sweep = None;
            let mut fixed_destination = true;
            let mut changed_tint = None;
            for &time in &times {
                if cancelled(job.options.stop) {
                    return None;
                }
                let (current, a) = at(time, &mut hash)?;
                if let Some(previous) = sweep {
                    fixed_destination &= previous == current;
                }
                sweep = Some(sweep.map_or(current, |r| union(r, current)));
                if a.to_bits() != amount.to_bits() {
                    // Only the final Tint amount can vary. Its target and input
                    // are fixed unit RGB. Include output rounding at both ends.
                    let bound = ((a - amount).abs() / 100.0 + 2.0 / 255.0).min(1.0);
                    changed_tint = Some(f64::max(changed_tint.unwrap_or_default(), bound));
                }
            }
            planes.push(Plane { before: old, swept: sweep?, fixed_destination, changed_tint });
        }
        Some(Self { stop: job.options.stop, reference, valid_frames, canvas, planes, hash })
    }

    /// Prove one picture at unchanged canvas coordinates for this entire batch.
    /// The caller must supply a completed reference from the same job and packer.
    pub(crate) fn holds_batch(cx: &'a crate::Cx<'_>, reference: u64, frames: &[u64]) -> bool {
        let Some(&first) = frames.first() else { return false };
        if frames.len() > MAX_FRAMES as usize || frames.windows(2).any(|pair| pair[0].checked_add(1) != Some(pair[1])) {
            return false;
        }
        let Some(end) = first.checked_add(frames.len() as u64) else { return false };
        let job = cx.job;
        if !job.options.strict_footage || job.options.staged_timeline || cx.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu) {
            return false;
        }
        // Only the settled movie path can carry the reference's read record
        // through an attached queue. Keep the public tile proof detached.
        let Some(comp) = job.project.comp(job.comp) else { return false };
        let plan = if job.output.format.is_movie() { movie_plan(job, comp) } else { native_plan(job, comp) };
        let Some(proof) = plan.and_then(|plan| Self::prepare(job, comp, plan, reference, first..end)) else { return false };
        // Decline every changed Tint, even one behind a fixed cover.
        if proof.planes.iter().any(|p| p.changed_tint.is_some()) {
            return false;
        }
        match proof.damage() {
            Damage::Whole => false,
            Damage::Nothing => true,
            Damage::Rect(_) => proof.stationary_writers(),
        }
    }

    /// Give every mover its entire swept box, including its old position.
    /// If even this enlarged stack has only stationary last writers, every
    /// possible moving pixel has a real, fixed opaque cover above it. A
    /// moving box hiding another mover cannot by itself authorize a hold.
    fn stationary_writers(&self) -> bool {
        let mut boxes = Vec::with_capacity(self.planes.len());
        let mut moving = 0u64;
        for (i, p) in self.planes.iter().rev().enumerate() {
            boxes.push(union(p.before, p.swept));
            if !p.fixed_destination || p.before != p.swept {
                moving |= 1u64 << i;
            }
        }
        effectcraft_render::opaque_writers(&boxes).is_some_and(|writers| writers & moving == 0) && !cancelled(self.stop)
    }

    /// Union of vacated and newly painted footprints over the entire interval.
    pub fn damage(&self) -> Damage {
        if cancelled(self.stop) {
            return Damage::Whole;
        }
        self.planes
            .iter()
            .filter(|p| !p.fixed_destination || p.swept != p.before || p.changed_tint.is_some())
            .map(|p| union(p.before, p.swept))
            .reduce(union)
            .map_or(Damage::Nothing, Damage::Rect)
    }

    /// Candidate bounds only. Ask `tile` about visibility in both pictures.
    pub(crate) fn destinations(&self) -> impl Iterator<Item = PxRect> + '_ {
        self.planes.iter().map(|p| p.swept)
    }

    /// The first intersecting plane in top-to-bottom order must own every
    /// destination pixel. Its matching local pixels must also have been visible.
    pub fn tile(&self, destination: PxRect) -> Option<Certificate<'_>> {
        if !inside(destination, self.canvas) || cancelled(self.stop) {
            return None;
        }
        let (i, plane) = self.planes.iter().enumerate().find(|(_, p)| intersects(p.swept, destination))?;
        if !plane.fixed_destination || !inside(destination, plane.swept) {
            return None;
        }
        let old = plane.before;
        let new = plane.swept;
        let x = |v: u32| v.checked_sub(new.x0)?.checked_add(old.x0);
        let y = |v: u32| v.checked_sub(new.y0)?.checked_add(old.y0);
        let support = PxRect { x0: x(destination.x0)?, y0: y(destination.y0)?, x1: x(destination.x1)?, y1: y(destination.y1)? };
        if !inside(support, old) || self.planes.iter().take(i).any(|p| intersects(p.before, support)) {
            return None;
        }
        let kind = if let Some(epsilon) = plane.changed_tint {
            Kind::Bounded { epsilon }
        } else if old == new {
            Kind::Identical
        } else {
            // Both origins are bounded by the native comp size.
            Kind::Affine { dx: new.x0 as i32 - old.x0 as i32, dy: new.y0 as i32 - old.y0 as i32 }
        };
        let mut hash = self.hash;
        hash_rect(&mut hash, destination);
        hash_rect(&mut hash, support);
        Some(Certificate { kind, reference: self.reference, valid_frames: &self.valid_frames, destination, support, closure: hash.finish(), stop: self.stop })
    }
}

fn hash_rect(hash: &mut Hash128, r: PxRect) {
    for n in [r.x0, r.y0, r.x1, r.y1] {
        hash.write(&n.to_le_bytes());
    }
}

fn eligible(job: &Job<'_>, comp: &Comp) -> bool {
    (1..=MAX_LAYERS).contains(&comp.layers.len()) && generated_canvas(job, comp)
}

/// Nothing but the CPU can draw this job, and nothing outside it takes what it encodes. Proofs
/// that do not see the job's settled compositor, or do not note what a frame was drawn from,
/// need this. The app attaches a GPU and a disk cache to every export.
fn detached(job: &Job<'_>) -> bool {
    job.accel.is_none() && job.options.kept.is_none()
}

fn generated_canvas(job: &Job<'_>, comp: &Comp) -> bool {
    !job.output.resize.enabled && generated_source(job, comp)
}

fn generated_source(job: &Job<'_>, comp: &Comp) -> bool {
    job.options.hardware.is_none() && !job.output.crop.enabled && generated_inputs(job, comp)
}

// Tile geometry is on the native grid. Exposure proofs may instead work
// at preview scale, but still require an uncropped canvas.
fn generated_inputs(job: &Job<'_>, comp: &Comp) -> bool {
    job.settings.resolution == 1.0 && job.settings.effective_scale(comp) == 1.0 && generated_pixels(job, comp)
}

fn generated_settings(job: &Job<'_>, comp: &Comp) -> bool {
    !job.output.crop.enabled && generated_base(job, comp)
}

fn generated_base(job: &Job<'_>, comp: &Comp) -> bool {
    job.options.hardware.is_none() && generated_pixels(job, comp)
}

fn generated_pixels(job: &Job<'_>, comp: &Comp) -> bool {
    let settings = job.settings;
    let color = &job.project.settings;
    let rate = comp.frame_rate;
    job.project.item(job.comp).is_some_and(|i| i.proxy.is_none())
        && job.output.channels == Channels::Rgb
        && !job.output.format.is_audio_only()
        && settings.quality == RenderQuality::Best
        && settings.field_render == FieldRender::Off
        && settings.effects == EffectsMode::Current
        && color.working_space.is_none()
        && color.output_space.is_none()
        && !color.blend_linear
        && !color.linearize
        && comp.renderer == Renderer::Classic3D
        && comp.essential.is_none()
        && comp.pixel_aspect == 1.0
        && comp.width > 0
        && comp.height > 0
        && comp.duration > Tick::ZERO
        && rate.num > 0
        && rate.den > 0
        && (effectcraft_project::limits::MIN_FPS..=effectcraft_project::limits::MAX_FPS).contains(&rate.as_f64())
}

fn native_plan<'a>(job: &'a Job<'_>, comp: &Comp) -> Option<ExportPlan<'a>> {
    if job.expr.is_some() || job.options.caches.is_some() || !detached(job) {
        return None;
    }
    movie_plan(job, comp)
}

fn movie_plan<'a>(job: &'a Job<'_>, comp: &Comp) -> Option<ExportPlan<'a>> {
    if job.project.settings.bit_depth != BitDepth::Bpc8 || !eligible(job, comp) {
        return None;
    }
    let plan = ExportPlan::compile(job).ok()?;
    let size = (comp.width, comp.height);
    (plan.requested_size() == size && plan.coded_size() == size && plan.render_depth() == BitDepth::Bpc8).then_some(plan)
}

/// Layer samples after project-depth effects and before normal blending.
/// Strips use source coordinates and must be fully inside the canvas.
#[derive(PartialEq)]
pub(crate) enum Paint {
    Flat([f32; 4]),
    Row(Vec<[f32; 4]>),
    Column(Vec<[f32; 4]>),
}

#[derive(PartialEq)]
pub(crate) struct Card {
    pub id: LayerId,
    pub visible: bool,
    pub rect: PxRect,
    pub paint: Paint,
    pub isolation: Option<Isolation>,
}

/// Ordinary cards (including matte inputs) already include their opacity.
/// Isolated cards apply it only after the matte and backdrop coverage.
#[derive(PartialEq)]
pub(crate) struct Isolation {
    pub mode: BlendMode,
    pub matte: Option<TrackMatte>,
    pub preserve: bool,
    pub opacity: f32,
}

impl Card {
    pub fn sample(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        let r = self.rect;
        if x < r.x0 || x >= r.x1 || y < r.y0 || y >= r.y1 {
            return None;
        }
        Some(match &self.paint {
            Paint::Flat(p) => *p,
            Paint::Row(row) => row[(x - r.x0) as usize],
            Paint::Column(column) => column[(y - r.y0) as usize],
        })
    }
}

/// Only a standalone ramp. Check all parameters before evaluating any,
/// including those of inactive sources. The renderer checks the actual
/// direction, shape and scatter separately at every sampled time.
fn ramp_stack(layer: &Layer) -> bool {
    let Some(fx) = layer.effects() else { return false };
    let [node] = fx.children.as_slice() else { return false };
    let Some(g) = node.as_group() else { return false };
    layer.switches.effects
        && g.enabled
        && matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.generate.gradientramp")
        && g.children.len() == 7
        && ["start", "end"].iter().all(|id| g.get(id).is_some_and(|p| keys(p, |v| matches!(v, Value::Vec2(c) if c.iter().all(|x| x.is_finite())))))
        && ["startColor", "endColor"].iter().all(|id| {
            g.get(id).is_some_and(|p| keys(p, |v| matches!(v, Value::Color(c) if c.iter().all(|x| (0.0..=1.0).contains(x)))))
        })
        && g.get("shape").is_some_and(|p| keys(p, |v| matches!(v, Value::Enum(0))))
        && g.get("scatter").is_some_and(|p| keys(p, |v| matches!(v, Value::Scalar(x) if *x == 0.0)))
        && g.get("blend").is_some_and(|p| keys(p, |v| matches!(v, Value::Scalar(x) if (0.0..=100.0).contains(x))))
}

/// The affine certificate compares a limited set of properties across time.
/// Here every active stack is actually evaluated at each requested sample.
/// Bound parameter work and reject external inputs even on trimmed layers.
fn uniform_stack(layer: &Layer) -> bool {
    let Some(fx) = layer.effects() else { return false };
    fx.children.len() <= MAX_EFFECTS
        && fx.children.iter().all(|node| {
            let Some(g) = node.as_group() else { return false };
            let GroupKind::Effect { effect } = &g.kind else { return false };
            layer.switches.effects
                && g.enabled
                && effectcraft_render::cache::pointwise_effect(effect)
                && !effectcraft_project::reads_other_frames(effect)
                && g.children.len() <= 32
                && g.children.iter().all(|child| {
                    child.as_prop().is_some_and(|p| {
                        keys(p, |v| match v {
                            Value::Scalar(x) => x.is_finite(),
                            Value::Color(c) => c.iter().all(|x| x.is_finite()),
                            Value::Bool(_) | Value::Enum(_) => true,
                            _ => false,
                        })
                    })
                })
        })
}

/// Reject unrelated exports once, before any batch locks a retained
/// picture or evaluates the layer stack. This never authorizes a draw.
pub(crate) fn tile_candidate(job: &Job<'_>) -> bool {
    if job.options.staged_timeline || !job.output.format.is_movie() || job.output.resize.enabled || job.output.channels != Channels::Rgb {
        return false;
    }
    let Some(comp) = job.project.comp(job.comp) else { return false };
    (1..=MAX_LAYERS).contains(&comp.layers.len())
        && generated_inputs(job, comp)
        && comp.layers.iter().all(|layer| matches!(layer.source, LayerSource::Solid { .. }) || tile_soundtrack(job, comp, layer))
}

fn tile_soundtrack(job: &Job<'_>, comp: &Comp, layer: &Layer) -> bool {
    let LayerSource::Footage { item } = layer.source else { return false };
    // A file with audio can still have a picture, a proxy, or a consumer
    // through a matte link. Reject all three even when trimmed or hidden.
    job.project.item(item).is_some_and(|i| matches!(&i.kind, ItemKind::Footage(f) if f.kind == effectcraft_project::FootageKind::Audio))
        && soundtrack(job, layer)
        && !comp.layers.iter().any(|l| l.track_matte.is_some_and(|m| m.layer == layer.id))
}

/// `reads` notes the files the poses are worked out from, if any.
/// Unlike packet reuse, this proof only supplies the negotiated picture to
/// the current encoder. A hardware hook can stay attached even on retry.
/// Every picture must pass solid_content before we sample any time.
/// A plain audio track has no picture reads and stays on the audio clock.
pub(crate) fn cards(
    cx: &crate::Cx<'_>,
    previous: Option<u64>,
    frames: &[u64],
    reads: Option<&effectcraft_render::reads::ReadLog>,
    mut times: Option<&mut Vec<(u64, f64)>>,
) -> Option<Vec<Vec<Card>>> {
    let mut start = times.as_ref().map(|_| web_time::Instant::now());
    let job = cx.job;
    let comp = cx.comp()?;
    if job.options.staged_timeline
        || !(1..=MAX_LAYERS).contains(&comp.layers.len())
        || !generated_inputs(job, comp)
        || frames.is_empty()
        || frames.len() > MAX_FRAMES as usize
        || !job.output.format.is_movie()
    {
        return None;
    }
    let plan = ExportPlan::compile(job).ok()?;
    let aperture = cx.aperture(comp)?;
    let (w, h) = aperture.size();
    if plan.coded_size() != (w, h) || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return None;
    }
    let canvas = PxRect { x0: 0, y0: 0, x1: comp.width, y1: comp.height };
    let mut renderer = cx.renderer_on(crate::JobRenderer::Cpu);
    renderer.reads = reads;
    renderer.expr = None;
    // Keep compact results out of a queue's caches and this job's effect plan.
    renderer.cache = None;
    renderer.effect_plan = None;
    let pipe = Pipe::of(&cx.project.settings);
    let mut sources = Vec::with_capacity(comp.layers.len());
    let mut has_ramp = false;
    for (i, layer) in comp.layers.iter().enumerate() {
        if comp.layers.iter().take(i).any(|l| l.id == layer.id) {
            return None;
        }
        if tile_soundtrack(job, comp, layer) {
            continue;
        }
        let ramp = ramp_stack(layer);
        // One strip per pose bounds retained samples across the batch.
        let allowed = if ramp { !has_ramp } else { uniform_stack(layer) };
        if !allowed {
            return None;
        }
        has_ramp |= ramp;
        // One level only. Validate even inactive and video-disabled inputs
        // before a missing sample can be interpreted as transparent black.
        if !linked_layer(comp, layer)
            || (layer.blend_mode == BlendMode::Screen && layer.track_matte.is_none() && !layer.preserve_transparency)
            || layer.track_matte.is_some_and(|tm| comp.layer(tm.layer).is_some_and(|m| m.preserve_transparency))
        {
            return None;
        }
        let source = Source::solid_content(job, layer, true)?;
        let [r, g, b] = source.color;
        sources.push((source, pipe.quantize_px([r, g, b, 1.0]), ramp));
    }
    if sources.is_empty() {
        return None;
    }
    let mut poses = Vec::with_capacity(frames.len() + 1);
    for index in previous.into_iter().chain(frames.iter().copied()) {
        let FrameSample::Progressive(t) = plan.sample(index)? else { return None };
        if cancelled(job.options.stop) || t < Tick::ZERO || t >= comp.duration {
            return None;
        }
        let ctx = renderer.eval_ctx(job.comp, t)?;
        let mut pose = Vec::with_capacity(sources.len());
        for (source, color, ramp) in &sources {
            if source.layer.is_active_at(t) {
                let (rect, opacity) = source.placement(&ctx, canvas)?;
                if !(0.0..=1.0).contains(&opacity) {
                    return None;
                }
                let opacity = opacity as f32;
                if opacity > 0.0 && inside(rect, canvas) {
                    let layer = source.layer;
                    let isolation = (layer.track_matte.is_some() || layer.preserve_transparency).then_some(Isolation {
                        mode: layer.blend_mode,
                        matte: layer.track_matte,
                        preserve: layer.preserve_transparency,
                        opacity,
                    });
                    // Validate the complete effect even when it lands outside
                    // this crop. A strip is indexed from the layer, not the crop.
                    let mut paint = source.paint(&renderer, &ctx, rect, *color, if isolation.is_some() { 1.0 } else { opacity }, *ramp)?;
                    let Some((hit, local)) = aperture.intersect(rect) else { continue };
                    match &mut paint {
                        Paint::Row(row) => {
                            row.truncate((hit.x1 - rect.x0) as usize);
                            row.drain(..(hit.x0 - rect.x0) as usize);
                        }
                        Paint::Column(col) => {
                            col.truncate((hit.y1 - rect.y0) as usize);
                            col.drain(..(hit.y0 - rect.y0) as usize);
                        }
                        Paint::Flat(_) => {}
                    }
                    pose.push(Card { id: layer.id, visible: layer.has_video(), rect: local, paint, isolation });
                }
            }
        }
        poses.push(pose);
        // Include setup and predecessor verification in the first
        // requested frame. The predecessor gets no second log entry.
        if poses.len() > usize::from(previous.is_some())
            && let (Some(times), Some(start)) = (times.as_deref_mut(), start.as_mut())
        {
            let now = web_time::Instant::now();
            times.push((index, now.duration_since(*start).as_secs_f64()));
            *start = now;
        }
    }
    Some(poses)
}

/// A slot names one complete picture, never a coded sample. When supplied, the
/// retained picture occupies slot zero and needs no draw. GOP passes can
/// request sparse indices in any order.
pub(crate) struct ExactBatch {
    pub draw: Vec<u64>,
    pub slots: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MovieProof {
    Planes,
    Splice,
    PrivateTrack,
    /// Every active pose is compared before the private HEVC writer's fixed geometry.
    Durations,
    // Incomplete until exposure::for_cycle refines every shutter.
    CycleCenters,
}

impl ExactBatch {
    pub fn new(job: &Job<'_>, previous: Option<u64>, frames: &[u64]) -> Option<Self> {
        let comp = job.project.comp(job.comp)?;
        Self::classify(job, comp, native_plan(job, comp)?, previous, frames, MovieProof::Planes)
    }

    /// A queue attaches layer caches and an expression host even to generated
    /// artwork. Neither is a source of proof. Require an expression-free tree
    /// and keep the completed planes and packets private to this Cx. An attached
    /// GPU or disk cache is no obstacle once the job has settled on the CPU: the
    /// caller notes what each reused picture was drawn from.
    pub(crate) fn for_pass(cx: &crate::Cx<'_>, previous: Option<u64>, frames: &[u64]) -> Option<Self> {
        Self::for_movie(cx, previous, frames, MovieProof::Planes)
    }

    /// A complete private track never captures or consumes persistent
    /// packets. The writer checks the draw logs before using the pictures
    /// and mixes independent audio layers on the original clock.
    pub(crate) fn for_private_track(cx: &crate::Cx<'_>, frames: &[u64]) -> Option<Self> {
        Self::for_movie(cx, None, frames, MovieProof::PrivateTrack)
    }

    /// The duration writer never captures or consumes CFR packets. Like a
    /// splice, it mixes independent audio layers on the original clock.
    pub(crate) fn for_durations(cx: &crate::Cx<'_>, previous: Option<u64>, frames: &[u64]) -> Option<Self> {
        if cx.options.hardware.is_some() && cx.hardware_open_refused.get().is_none() {
            return None;
        }
        // Retain the existing visibility proof only on its original byte canvas.
        let comp = cx.comp()?;
        let whole_pose = cx.options.hardware.is_some()
            || cx.output.crop.enabled
            || cx.project.settings.bit_depth != BitDepth::Bpc8
            || cx.job.project.settings.bit_depth != BitDepth::Bpc8
            || comp.layers.iter().any(|l| l.track_matte.is_some() || l.preserve_transparency);
        let proof = if whole_pose { MovieProof::Durations } else { MovieProof::PrivateTrack };
        Self::for_movie(cx, previous, frames, proof)
    }

    pub(crate) fn for_splice(cx: &crate::Cx<'_>, frames: &[u64]) -> Option<Self> {
        use effectcraft_project::render_queue::{OutputFormat, RateControlMode};

        // The shared MP4 loop seals disk capture before emitting undrawn
        // groups. It checks stream independence and codec state before planning.
        let queued_movie = cx.splice_replay
            && matches!(cx.output.format, OutputFormat::Hevc | OutputFormat::Av1)
            && cx.output.codec.rate_control == RateControlMode::Quality
            && cx.job.sink.is_none();
        if !queued_movie && !detached(cx.job) {
            return None;
        }
        Self::for_movie(cx, None, frames, MovieProof::Splice)
    }

    fn for_movie(cx: &crate::Cx<'_>, previous: Option<u64>, frames: &[u64], proof: MovieProof) -> Option<Self> {
        if !cx.options.strict_footage || cx.options.staged_timeline || !cx.sound() {
            return None;
        }
        let job = cx.job;
        if cx.choice()?.renderer != crate::JobRenderer::Cpu {
            return None;
        }
        let comp = job.project.comp(job.comp)?;
        // Only complete equal canvases survive the same fixed output resize.
        // Never scale an affine footprint, a hidden region or a splice proof.
        let plan = if proof == MovieProof::Durations {
            if cx.deferred()
                || cx.frame_times.is_some()
                || !(1..=MAX_LAYERS).contains(&comp.layers.len())
                || job.settings.resolution != 1.0
                || job.settings.effective_scale(comp) != 1.0
                || !generated_pixels(job, comp)
            {
                return None;
            }
            let plan = ExportPlan::compile(job).ok()?;
            (plan.render_depth() == cx.project.settings.bit_depth).then_some(plan)?
        } else if proof == MovieProof::PrivateTrack || (proof == MovieProof::Planes && job.output.resize.enabled) {
            if cx.deferred()
                || cx.frame_times.is_some()
                || !(1..=MAX_LAYERS).contains(&comp.layers.len())
                || job.project.settings.bit_depth != BitDepth::Bpc8
                || !generated_source(job, comp)
            {
                return None;
            }
            let plan = ExportPlan::compile(job).ok()?;
            (plan.render_depth() == BitDepth::Bpc8).then_some(plan)?
        } else {
            movie_plan(job, comp)?
        };
        Self::classify(job, comp, plan, previous, frames, proof)
    }

    fn classify(job: &Job<'_>, comp: &Comp, plan: ExportPlan<'_>, previous: Option<u64>, frames: &[u64], kind: MovieProof) -> Option<Self> {
        if frames.is_empty() || frames.len() > MAX_FRAMES as usize || !job.output.format.is_movie() {
            return None;
        }
        // A matte needs the complete stack, including a hidden provider.
        let linked = matches!(kind, MovieProof::Splice | MovieProof::Durations) && comp.layers.iter().any(|l| l.track_matte.is_some() || l.preserve_transparency);
        let mut inputs = Vec::new();
        inputs.try_reserve_exact(comp.layers.len()).ok()?;
        for (i, layer) in comp.layers.iter().enumerate() {
            if cancelled(job.options.stop) || comp.layers.iter().take(i).any(|l| l.id == layer.id) {
                return None;
            }
            if matches!(kind, MovieProof::Splice | MovieProof::PrivateTrack | MovieProof::Durations) && soundtrack(job, layer) {
                continue;
            }
            let supported = if kind == MovieProof::CycleCenters { cycle_layer(comp, layer) } else if linked { linked_layer(comp, layer) } else { independent(layer) };
            if !supported || !transform_properties(layer, true, linked) {
                return None;
            }
            let tint = match layer.source {
                LayerSource::Solid { item } => {
                    let source = job.project.item(item)?;
                    let ItemKind::Solid(s) = &source.kind else { return None };
                    if source.proxy.is_some() || s.width == 0 || s.height == 0 || s.pixel_aspect != 1.0 || !s.color.iter().all(|v| (0.0..=1.0).contains(v)) {
                        return None;
                    }
                    pointwise_stack(layer, &mut Hash128::default())?
                }
                LayerSource::Shape if fixed_shape(layer.props.sub("contents")?, 8, &mut 256) => pointwise_stack(layer, &mut Hash128::default())?,
                LayerSource::Text if fixed_title(job, comp, layer) => None,
                _ => return None,
            };
            let tr = layer.transform()?;
            // Use the original stack index even if splice omitted an audio layer.
            let bit = 1u64 << (comp.layers.len() - 1 - i);
            let rotation = if linked { tr.get("rotation").filter(|p| p.is_animated()) } else { None };
            inputs.push((bit, layer, tr.get("position")?, tr.get("opacity")?, tint, rotation));
        }

        if inputs.is_empty() {
            return None;
        }
        // Refine the sample equivalence classes one layer at a time. Keep only
        // the current layer's values and the previous class for each sample.
        let mut times = Vec::new();
        times.try_reserve_exact(frames.len() + 1).ok()?;
        for index in previous.into_iter().chain(frames.iter().copied()) {
            let FrameSample::Progressive(t) = plan.sample(index)? else { return None };
            if t < Tick::ZERO || t >= comp.duration {
                return None;
            }
            times.push(t);
        }
        // A hidden provider still determines the consumer's mask. Preserve
        // Transparency and Screen also depend on the accumulated backdrop.
        let complete = linked || matches!(kind, MovieProof::CycleCenters | MovieProof::Durations);
        let hidden = if complete { vec![0; times.len()] } else { visibility::hidden_positions(job, comp, &times)? };
        let mut slots = vec![0; times.len()];
        let mut distinct = Vec::with_capacity(times.len());
        for (bit, layer, position, opacity, tint, rotation) in inputs {
            distinct.clear();
            for ((&t, slot), &covered) in times.iter().zip(&mut slots).zip(&hidden) {
                if cancelled(job.options.stop) {
                    return None;
                }
                let sample = if layer.is_active_at(t) {
                    t.0.checked_sub(layer.start_time.0)?;
                    let ctx = EvalCtx::new(job.project, job.comp, comp, t);
                    let Value::Vec3(p) = ctx.value(layer, position) else { return None };
                    if !p.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let percent = |prop| match ctx.value(layer, prop) {
                        Value::Scalar(v) if (0.0..=100.0).contains(&v) => Some(v.to_bits()),
                        _ => None,
                    };
                    let amount = match tint {
                        Some(prop) => percent(prop)?,
                        None => 0,
                    };
                    let angle = match rotation {
                        Some(prop) => match ctx.value(layer, prop) {
                            Value::Scalar(v) if v.is_finite() => v.to_bits(),
                            _ => return None,
                        },
                        None => 0,
                    };
                    let alpha = percent(opacity)?;
                    let keep_position = complete || (covered & bit == 0 && alpha != 0.0f64.to_bits());
                    Some((keep_position.then(|| p.map(f64::to_bits)), alpha, amount, angle))
                } else {
                    None
                };
                let input = (*slot, sample);
                *slot = match distinct.iter().position(|other| *other == input) {
                    Some(i) => i,
                    None => {
                        distinct.push(input);
                        distinct.len() - 1
                    }
                };
            }
        }
        let base = usize::from(previous.is_some());
        if previous.is_some() {
            slots.remove(0);
        }
        let mut draw = Vec::with_capacity(distinct.len().checked_sub(base)?);
        for (&slot, &index) in slots.iter().zip(frames) {
            if slot == base + draw.len() {
                draw.push(index);
            }
        }
        Some(Self { draw, slots })
    }
}

/// Independent layers may filter their own artwork before compositing.
/// Neither of these built-ins reads the clock, files or neighbouring frames.
fn fixed_filters(fx: &PropGroup) -> bool {
    fx.children.len() <= MAX_EFFECTS
        && fx.children.iter().all(|n| {
            n.as_group().is_some_and(|g| {
                matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(), "ec.perspective.dropshadow" | "ec.stylize.glow")) && flat_fixed(g)
            })
        })
}

fn fixed(p: &Property) -> bool {
    p.expr.is_none() && p.keys.is_empty() && !matches!(p.value, Value::Layer(_))
}

fn flat_fixed(g: &PropGroup) -> bool {
    g.children.len() <= 24 && g.children.iter().all(|n| n.as_prop().is_some_and(fixed))
}

fn fixed_title(job: &Job<'_>, comp: &Comp, layer: &Layer) -> bool {
    let (Some(text), Some(fx)) = (layer.props.sub("text"), layer.effects()) else { return false };
    if text.children.len() != 5
        || !matches!(text.kind, GroupKind::Plain)
        || !text.get("sourceText").is_some_and(fixed)
        || !text.get("perChar3d").is_some_and(|p| fixed(p) && matches!(p.value, Value::Bool(false)))
        || !text.sub("animators").is_some_and(|g| g.children.is_empty())
        || !text.sub("pathOptions").is_some_and(flat_fixed)
        || !text.sub("moreOptions").is_some_and(flat_fixed)
        || !fixed_filters(fx)
    {
        return false;
    }
    let ctx = EvalCtx::new(job.project, job.comp, comp, Tick::ZERO);
    effectcraft_render::text::plain_bundled_text(&ctx, layer)
}

/// The only inputs permitted to vary are the transforms of these shapes.
/// Every other layer is independent and active for the full composition.
/// Unlike ExactBatch, this grants no equality at a moving layer's pixels.
pub(crate) fn card_movers(job: &Job<'_>) -> Option<Vec<effectcraft_project::LayerId>> {
    let comp = job.project.comp(job.comp)?;
    let plan = ExportPlan::compile(job).ok()?;
    let size = (comp.width, comp.height);
    if !generated_canvas(job, comp)
        || !(1..=48).contains(&comp.layers.len())
        || job.project.settings.bit_depth != BitDepth::Bpc8
        || plan.render_depth() != BitDepth::Bpc8
        || plan.requested_size() != size
        || plan.coded_size() != size
        || job.options.staged_timeline
        || !job.options.strict_footage
        || !comp.width.is_multiple_of(2)
        || !comp.height.is_multiple_of(2)
    {
        return None;
    }
    let mut movers = Vec::new();
    let mut rotates = false;
    for (i, layer) in comp.layers.iter().enumerate() {
        if cancelled(job.options.stop)
            || comp.layers.iter().take(i).any(|l| l.id == layer.id)
            || !independent(layer)
            || layer.in_point > Tick::ZERO
            || layer.out_point < comp.duration
            || layer.start_time != Tick::ZERO
            || !transform_properties(layer, true, true)
        {
            return None;
        }
        let tr = layer.transform()?;
        let moving = tr.any_animated();
        match layer.source {
            LayerSource::Shape if fixed_shape(layer.props.sub("contents")?, 8, &mut 256) => {
                if moving {
                    if !layer.effects()?.children.is_empty() || movers.len() >= 4 {
                        return None;
                    }
                    movers.push(layer.id);
                    rotates |= tr.get("rotation")?.is_animated();
                } else if !fixed_filters(layer.effects()?) {
                    return None;
                }
            }
            LayerSource::Text if !moving && fixed_title(job, comp, layer) => {}
            LayerSource::Solid { item } if !moving && layer.effects()?.children.is_empty() => {
                let source = job.project.item(item)?;
                let ItemKind::Solid(solid) = &source.kind else { return None };
                if source.proxy.is_some() || solid.width == 0 || solid.height == 0 || solid.pixel_aspect != 1.0 || !solid.color.iter().all(|c| c.is_finite()) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    // Keep the ordinary whole-pose planner for position/opacity-only jobs.
    rotates.then_some(movers)
}

/// Allow only known geometric primitives and paints. A negative list of
/// animated properties would miss Wiggle Paths and Wiggle Transform.
fn fixed_shape(group: &PropGroup, depth: usize, remaining: &mut usize) -> bool {
    if depth == 0 || group.children.len() > *remaining || !matches!(group.kind, GroupKind::Plain | GroupKind::Indexed) {
        return false;
    }
    *remaining -= group.children.len();
    group.children.iter().all(|node| match node {
        effectcraft_project::Node::Prop(p) => {
            p.expr.is_none()
                && !p.is_animated()
                && !matches!(p.value, Value::Layer(_) | Value::Text(_) | Value::Str(_))
                && (p.match_id != "blend" || matches!(p.value, Value::Enum(0)))
        }
        effectcraft_project::Node::Group(g) => {
            matches!(
                g.match_id.as_str(),
                "contents" | "group" | "transform" | "rect" | "ellipse" | "star" | "path" | "fill" | "stroke" | "dashes" | "taper" | "wave"
            ) && fixed_shape(g, depth - 1, remaining)
        }
    })
}

// The renderer returns no source image for audio-only footage. A proxy,
// adjustment, matte or solo switch can still affect other pixels. Require
// ordinary unconnected layers on both sides of this exception. Sound stays
// on the destination timeline and is never part of the packet dictionary.
fn soundtrack(job: &Job<'_>, layer: &Layer) -> bool {
    let LayerSource::Footage { item } = layer.source else { return false };
    let Some(source) = job.project.item(item) else { return false };
    source.proxy.is_none()
        && matches!(&source.kind, ItemKind::Footage(f) if f.has_audio && !f.has_video && !f.missing)
        && independent_settings(layer)
        && plain_properties(layer, true)
        && layer.effects().is_some_and(|fx| fx.children.is_empty())
        && layer
            .props
            .sub("audio")
            .is_some_and(|audio| matches!(audio.kind, GroupKind::Plain) && audio.children.len() == 1 && audio.get("levels").is_some_and(|p| p.expr.is_none()))
}

fn independent(layer: &Layer) -> bool {
    layer.has_video() && independent_settings(layer)
}

fn independent_settings(layer: &Layer) -> bool {
    layer.track_matte.is_none() && !layer.switches.motion_blur && standalone_settings(layer)
}

// A matte can be sampled with its video switch off. Require its own
// independently evaluated pose in the same tuple and refuse chains.
fn cycle_layer(comp: &Comp, layer: &Layer) -> bool {
    // A blurred layer must have a constant, unfiltered source. A hidden
    // matte provider still needs a separate proof for its own shutter.
    let can_sample = || {
        layer.has_video()
            && matches!(layer.source, LayerSource::Solid { .. })
            && layer.effects().is_some_and(|fx| fx.children.is_empty())
            && layer.transform().and_then(|tr| tr.get("opacity")).is_some_and(fixed)
    };
    standalone_settings(layer)
        && (!layer.switches.motion_blur || can_sample())
        && (layer.has_video() || comp.layers.iter().any(|l| l.track_matte.is_some_and(|m| m.layer == layer.id)))
        && layer.track_matte.is_none_or(|m| m.layer != layer.id && comp.layer(m.layer).is_some_and(|source| source.track_matte.is_none()))
}

fn standalone_settings(layer: &Layer) -> bool {
    layer.blend_mode == WarpOpts::default().mode && !layer.preserve_transparency && simple_2d(layer)
}

/// Every provider is classified in the same pass as its consumers, even
/// when its video switch is off. Refuse chains and audio-only providers
/// before the soundtrack exception can omit an input from the proof.
fn linked_layer(comp: &Comp, layer: &Layer) -> bool {
    !layer.switches.motion_blur
        && simple_2d(layer)
        && matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
        && (layer.has_video() || comp.layers.iter().any(|l| l.track_matte.is_some_and(|m| m.layer == layer.id)))
        && layer.track_matte.is_none_or(|m| {
            m.layer != layer.id
                && comp.layer(m.layer).is_some_and(|source| {
                    source.track_matte.is_none() && matches!(source.source, LayerSource::Solid { .. } | LayerSource::Shape)
                })
        })
}

fn simple_2d(layer: &Layer) -> bool {
    let sw = &layer.switches;
    !sw.solo
        && !sw.guide
        && !sw.collapse
        && !sw.adjustment
        && sw.frame_blend == FrameBlend::Off
        && sw.quality == Quality::Best
        && sw.sampling == Sampling::Bilinear
        && !layer.is_3d()
        && layer.parent.is_none()
        && layer.auto_orient == AutoOrient::Off
        && !layer.environment
        && !layer.environment_background
        && layer.stretch == 100.0
}

/// Structural hint only. Never use this to reuse pixels. Unlike the exact
/// canvas tests, a GPU, a disk cache or a declined helper is harmless here.
pub(crate) fn solid_motion(job: &Job<'_>, comp: &Comp) -> Option<bool> {
    if !(1..=MAX_LAYERS).contains(&comp.layers.len()) || job.project.item(job.comp)?.proxy.is_some() || comp.essential.is_some() {
        return None;
    }
    let mut moving = false;
    for layer in &comp.layers {
        if !layer.effects()?.children.is_empty() {
            return None;
        }
        Source::solid(job, layer, false)?;
        moving |= layer.transform()?.get("position")?.is_animated();
    }
    Some(moving)
}

struct Source<'a> {
    layer: &'a Layer,
    size: (u32, u32),
    color: [f32; 3],
    amount: Option<&'a Property>,
}

impl<'a> Source<'a> {
    fn solid(job: &Job<'_>, layer: &'a Layer, sample_opacity: bool) -> Option<Self> {
        if !independent(layer) {
            return None;
        }
        Self::solid_content(job, layer, sample_opacity)
    }

    fn solid_content(job: &Job<'_>, layer: &'a Layer, sample_opacity: bool) -> Option<Self> {
        let LayerSource::Solid { item } = layer.source else { return None };
        let source = job.project.item(item)?;
        let ItemKind::Solid(solid) = &source.kind else { return None };
        if source.proxy.is_some()
            || solid.pixel_aspect != 1.0
            || solid.width == 0
            || solid.height == 0
            // Stay below the renderer's solid_size downscaling threshold.
            || u64::from(solid.width) * u64::from(solid.height) > 16_000_000
            || !solid.color.iter().all(|c| c.to_bits() <= 1.0_f32.to_bits())
            || !plain_properties(layer, sample_opacity)
        {
            return None;
        }
        Some(Self { layer, size: (solid.width, solid.height), color: solid.color, amount: None })
    }

    fn read(job: &Job<'_>, layer: &'a Layer, hash: &mut Hash128) -> Option<Self> {
        let mut source = Self::solid(job, layer, false)?;
        let LayerSource::Solid { item } = layer.source else { return None };
        hash.write_u64(layer.id.0);
        hash.write_u64(item.0);
        for c in source.color {
            hash.write(&c.to_bits().to_le_bytes());
        }
        source.amount = pointwise_stack(layer, hash)?;
        Some(source)
    }

    fn paint(&self, renderer: &effectcraft_render::Renderer, ctx: &EvalCtx, rect: PxRect, color: [f32; 4], opacity: f32, ramp: bool) -> Option<Paint> {
        let fade = |pixel: [f32; 4]| (pixel[3] == 1.0 && pixel.iter().all(|v| (0.0..=1.0).contains(v))).then(|| pixel.map(|v| v * opacity));
        if ramp {
            if (rect.x1 - rect.x0, rect.y1 - rect.y0) != self.size {
                return None;
            }
            let mut strip = renderer.solid_ramp_strip(ctx, self.layer, color)?;
            for p in &mut strip.data {
                *p = fade(*p)?;
            }
            return match (strip.width, strip.height) {
                (w, 1) if w == self.size.0 && strip.data.len() == w as usize => Some(Paint::Row(strip.data)),
                (1, h) if h == self.size.1 && strip.data.len() == h as usize => Some(Paint::Column(strip.data)),
                _ => None,
            };
        }
        let pixel = if self.layer.effects()?.children.is_empty() { color } else { renderer.uniform_effect_pixel(ctx, self.layer, color)? };
        Some(Paint::Flat(fade(pixel)?))
    }

    fn placement(&self, ctx: &EvalCtx<'_>, canvas: PxRect) -> Option<(PxRect, f64)> {
        let layer = self.layer;
        ctx.time.0.checked_sub(layer.start_time.0)?;
        if !layer.is_active_at(ctx.time) {
            return None;
        }
        // A unit-scale solid has zero buffer offset. At full resolution this
        // is the rasterizer's actual matrix, including anchor and pixel aspect.
        let matrix = ctx.layer_to_comp(layer).0;
        let inv = matrix.inverse()?;
        let x = matrix.0[0][2];
        let y = matrix.0[1][2];
        if matrix.0 != [[1.0, 0.0, x], [0.0, 1.0, y], [0.0, 0.0, 1.0]]
            || !(-f64::from(self.size.0)..=f64::from(canvas.x1)).contains(&x)
            || !(-f64::from(self.size.1)..=f64::from(canvas.y1)).contains(&y)
            || x.fract() != 0.0
            || y.fract() != 0.0
            || !Warp::<Box<Image>>::is_copy(&inv, &WarpOpts::default())
        {
            return None;
        }
        // Clip after translating both ends. Clipping the origin before
        // adding the extent would invent pixels on the trailing edge.
        let rect = PxRect {
            x0: x.max(0.0) as u32,
            y0: y.max(0.0) as u32,
            x1: (x + f64::from(self.size.0)).min(f64::from(canvas.x1)) as u32,
            y1: (y + f64::from(self.size.1)).min(f64::from(canvas.y1)) as u32,
        };
        Some((rect, ctx.opacity(layer)))
    }

    fn opaque_rect(&self, ctx: &EvalCtx<'_>, canvas: PxRect) -> Option<PxRect> {
        let (rect, opacity) = self.placement(ctx, canvas)?;
        // Affine copies require complete local support at both poses.
        if opacity != 1.0 || !inside(rect, canvas) || (rect.x1 - rect.x0, rect.y1 - rect.y0) != self.size {
            return None;
        }
        Some(rect)
    }

    fn sample(&self, ctx: &EvalCtx<'_>, canvas: PxRect, hash: &mut Hash128) -> Option<(PxRect, f64)> {
        let rect = self.opaque_rect(ctx, canvas)?;
        let layer = self.layer;
        let amount = match self.amount {
            Some(p) => match ctx.value(layer, p) {
                Value::Scalar(v) if (0.0..=100.0).contains(&v) => v,
                _ => return None,
            },
            None => 0.0,
        };
        hash_rect(hash, rect);
        hash.write_u64(amount.to_bits());
        Some((rect, amount))
    }
}

/// Bound the work *before* evaluating a keyframed property. Restrict the
/// values and the ease vectors that the keyframe evaluator can copy.
fn keys(p: &Property, valid: impl Fn(&Value) -> bool) -> bool {
    p.expr.is_none()
        && valid(&p.value)
        && p.keys.len() <= MAX_KEYS
        && p.keys.windows(2).all(|k| k[0].time < k[1].time && k[1].time.0.checked_sub(k[0].time.0).is_some())
        && p.keys.iter().all(|k| {
            !k.muted
                && valid(&k.value)
                && k.in_ease.len() <= 3
                && k.out_ease.len() <= 3
                && k.in_ease.iter().chain(&k.out_ease).all(|e| e.speed.is_finite() && e.influence.is_finite())
                && k.spatial_in.iter().chain(&k.spatial_out).all(|x| x.is_finite())
        })
}

fn plain_properties(layer: &Layer, sample_opacity: bool) -> bool {
    transform_properties(layer, sample_opacity, false)
}

fn transform_properties(layer: &Layer, sample_opacity: bool, sample_rotation: bool) -> bool {
    let root = &layer.props;
    let content = matches!(layer.source, LayerSource::Shape | LayerSource::Text | LayerSource::Footage { .. });
    if !matches!(root.kind, GroupKind::Plain) || root.children.len() != 4 + usize::from(content) {
        return false;
    }
    // Require all four groups exactly once. No styles, remap, masks,
    // Essential Properties, alternate positions or nested property trees.
    let (Some(tr), Some(masks), Some(fx), Some(material)) = (layer.transform(), layer.masks(), layer.effects(), root.sub("materialOptions")) else {
        return false;
    };
    if ![tr, masks, fx, material].iter().all(|g| matches!(g.kind, GroupKind::Plain))
        || !masks.children.is_empty()
        || material.children.len() > 9
        || !material.children.iter().all(|n| n.as_prop().is_some_and(|p| p.expr.is_none() && !p.is_animated()))
        || tr.children.len() != 8
    {
        return false;
    }
    tr.children.iter().all(|n| {
        let Some(p) = n.as_prop() else { return false };
        if p.expr.is_some() || p.match_id.len() > 16 || !tr.get(&p.match_id).is_some_and(|first| std::ptr::eq(first, p)) {
            return false;
        }
        if p.match_id == "position" {
            return keys(p, |v| matches!(v, Value::Vec3(x) if x.iter().all(|c| c.is_finite())));
        }
        if sample_rotation && p.match_id == "rotation" {
            return keys(p, |v| matches!(v, Value::Scalar(x) if x.is_finite()));
        }
        if sample_opacity && p.match_id == "opacity" {
            return keys(p, |v| matches!(v, Value::Scalar(x) if (0.0..=100.0).contains(x)));
        }
        !p.is_animated()
            && match (p.match_id.as_str(), &p.value) {
                ("anchor" | "scale" | "orientation", Value::Vec3(v)) => v.iter().all(|c| c.is_finite()),
                ("rotationX" | "rotationY" | "rotation", Value::Scalar(v)) => v.is_finite(),
                ("opacity", Value::Scalar(100.0)) => true,
                _ => false,
            }
    })
}

/// Read the registry instances produced by effectcraft_effects::instantiate.
/// These two color_fx kernels map straight RGB at one pixel, preserve alpha
/// and read no history. Require their entire flat parameter sets. In
/// particular, never infer locality from an effect's category or display name.
fn pointwise_stack<'a>(layer: &'a Layer, hash: &mut Hash128) -> Option<Option<&'a Property>> {
    let effects = &layer.effects()?.children;
    if effects.len() > MAX_EFFECTS || (!effects.is_empty() && !layer.switches.effects) {
        return None;
    }
    hash.write_u64(effects.len() as u64);
    let mut amount = None;
    for (index, node) in effects.iter().enumerate() {
        let g = node.as_group()?;
        let GroupKind::Effect { effect } = &g.kind else { return None };
        if !g.enabled || effectcraft_project::reads_other_frames(effect) {
            return None;
        }
        let (colors, control): (&[&str], _) = match effect.as_str() {
            "ec.color.tint" => (&["black", "white"], "amount"),
            "ec.color.tritone" => (&["highlights", "midtones", "shadows"], "blend"),
            _ => return None,
        };
        if g.children.len() != colors.len() + 1 {
            return None;
        }
        hash.write(effect.as_bytes());
        hash.write_u64(g.uid);
        for name in colors {
            let p = g.get(name)?;
            let Value::Color(c) = p.value else { return None };
            if p.expr.is_some() || p.is_animated() || c[3] != 1.0 || !c.iter().all(|x| x.to_bits() <= 1.0_f64.to_bits()) {
                return None;
            }
            for v in c {
                hash.write_u64(v.to_bits());
            }
        }
        let p = g.get(control)?;
        if !keys(p, |v| matches!(v, Value::Scalar(x) if (0.0..=100.0).contains(x))) {
            return None;
        }
        if control == "amount" && index + 1 == effects.len() {
            amount = Some(p);
        } else {
            let Value::Scalar(v) = p.value else { return None };
            if p.is_animated() {
                return None;
            }
            hash.write_u64(v.to_bits());
        }
    }
    Some(amount)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{Keyframe, Project, Solid, build};
    use effectcraft_time::FrameRate;

    #[test]
    fn queue_title_holds_require_static_effects_and_a_bundled_face() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(128, 64, rate, rate.tick_of(12));
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (128, 64), None);
        let Value::Text(doc) = &mut title.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.text = "Title".into();
        let mut ids = build::Ids(&mut project.next_id);
        for name in ["ec.perspective.dropshadow", "ec.stylize.glow"] {
            let fx = effectcraft_effects::instantiate(effectcraft_effects::find(name).unwrap(), &mut ids, name, [128.0, 64.0]);
            title.props.sub_mut("effects").unwrap().children.push(fx.into());
        }
        comp.layers.push(title);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let cache = effectcraft_render::LayerCache::new(1024);
        let plan = |project: &Project| {
            let job = Job {
                project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::Hevc),
                path: "title.mp4",
                expr: None,
                footage: &effectcraft_render::NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage: true, caches: Some(crate::JobCaches { cpu: &cache, gpu: &cache }), ..Default::default() },
            };
            ExactBatch::for_pass(&crate::Cx::new(&job), Some(1), &[3, 4, 5])
        };
        assert!(plan(&project).unwrap().draw.is_empty());
        let mut changed = project.clone();
        let props = &mut changed.comp_mut(id).unwrap().layers[0].props;
        props.prop_mut("effects/#1/softness").unwrap().keys =
            [(3, 0.0), (4, 10.0), (5, 0.0)].into_iter().map(|(i, v)| Keyframe::new(rate.tick_of(i), Value::Scalar(v))).collect();
        assert!(plan(&changed).is_none());
        let mut changed = project.clone();
        let animator = build::text_animator(&mut build::Ids(&mut changed.next_id), "Animator", vec![]);
        let props = &mut changed.comp_mut(id).unwrap().layers[0].props;
        props.sub_mut("text").unwrap().sub_mut("animators").unwrap().children.push(animator.into());
        assert!(plan(&changed).is_none());
        let props = &mut project.comp_mut(id).unwrap().layers[0].props;
        let Value::Text(doc) = &mut props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.font = "External".into();
        assert!(plan(&project).is_none());
    }

    #[test]
    fn exact_batch_checks_every_layer_even_when_trimmed_and_rejects_untracked_reads() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(16, 8, rate, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [1.0, 0.0, 0.0], width: 16, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut pulse = build::layer(&mut project, &comp, "Pulse", LayerSource::Solid { item }, (16, 8), None);
        pulse.in_point = rate.tick_of(4);
        pulse.out_point = rate.tick_of(5);
        comp.layers.push(pulse);
        let shape = build::layer(&mut project, &comp, "Artwork", LayerSource::Shape, (16, 8), None);
        comp.layers.push(shape);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let cache = effectcraft_render::LayerCache::new(1024);
        let plan = |project: &Project, fields, shared| {
            let job = Job {
                project,
                comp: id,
                settings: &RenderSettings { field_render: fields, ..Default::default() },
                output: &OutputModule::for_format(OutputFormat::H264),
                path: "out.mp4",
                expr: None,
                footage: &effectcraft_render::NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: crate::JobOptions {
                    strict_footage: true,
                    caches: if shared { Some(crate::JobCaches { cpu: &cache, gpu: &cache }) } else { None },
                    ..Default::default()
                },
            };
            ExactBatch::new(&job, None, &[0, 4, 8])
        };
        let batch = plan(&project, FieldRender::Off, false).unwrap();
        assert_eq!(batch.slots[0], batch.slots[2]);
        assert_ne!(batch.slots[0], batch.slots[1], "the second layer cannot merge classes split by the first");
        assert!(plan(&project, FieldRender::UpperFirst, false).is_none());
        assert!(plan(&project, FieldRender::Off, true).is_none());
        project.comp_mut(id).unwrap().layers[0].switches.motion_blur = true;
        assert!(plan(&project, FieldRender::Off, false).is_none());
        project.comp_mut(id).unwrap().layers[0].switches.motion_blur = false;
        project.comp_mut(id).unwrap().layers[1].props.prop_mut("transform/opacity").unwrap().expr =
            Some(effectcraft_project::Expression { text: "time < 0.1 ? 100 : 0".into(), enabled: true });
        assert!(plan(&project, FieldRender::Off, false).is_none(), "an expression is not a static value");
        project.comp_mut(id).unwrap().layers[1].props.prop_mut("transform/opacity").unwrap().expr = None;
        let wiggle = build::shape_simple_op(&mut build::Ids(&mut project.next_id), "wiggle").unwrap();
        let group = build::shape_group(&mut build::Ids(&mut project.next_id), "Nested", vec![wiggle]);
        project.comp_mut(id).unwrap().layers[1].props.sub_mut("contents").unwrap().children.push(group.into());
        assert!(plan(&project, FieldRender::Off, false).is_none(), "unkeyed clock read");
    }

    #[test]
    fn inactive_layers_still_veto_holds_and_changed_tint_cannot_authorize_one() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(16, 8, rate, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [1.0, 0.0, 0.0], width: 16, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut trimmed = build::layer(&mut project, &comp, "Trimmed", LayerSource::Solid { item }, (16, 8), None);
        trimmed.in_point = rate.tick_of(4);
        trimmed.out_point = rate.tick_of(5);
        comp.layers.push(trimmed);
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (16, 8), None);
        let spec = effectcraft_effects::find("ec.color.tint").unwrap();
        let mut tint = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), "Tint", [16.0, 8.0]);
        tint.get_mut("amount").unwrap().keys = vec![Keyframe::new(rate.tick_of(5), Value::Scalar(0.0)), Keyframe::new(rate.tick_of(6), Value::Scalar(100.0))];
        card.props.sub_mut("effects").unwrap().children.push(tint.into());
        comp.layers.push(card);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let stop = AtomicBool::new(false);
        let holds = |project: &Project, reference, frames: &[u64]| {
            let job = Job {
                project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::default(),
                path: "out.mp4",
                expr: None,
                footage: &effectcraft_render::NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage: true, stop: Some(&stop), ..Default::default() },
            };
            Certifier::holds_batch(&crate::Cx::new(&job), reference, frames)
        };
        assert!(holds(&project, 0, &[1, 2]));
        assert!(!holds(&project, 0, &[1, 3]), "gaps");
        assert!(!holds(&project, 2, &[3, 4, 5]), "interior activation");
        assert!(!holds(&project, 5, &[6]), "changed Tint");
        project.comp_mut(id).unwrap().layers[0].switches.solo = true;
        assert!(!holds(&project, 0, &[1, 2]), "trimmed solo layer");
        project.comp_mut(id).unwrap().layers[0].switches.solo = false;
        stop.store(true, Ordering::Relaxed);
        assert!(!holds(&project, 0, &[1, 2]), "cancelled job");
    }
}
