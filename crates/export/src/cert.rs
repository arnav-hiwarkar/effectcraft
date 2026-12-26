//! Job-local proofs about opaque CPU canvas pixels, before packing or encoding.
//! Missing proof means render. Never use the closure hash as evidence of equality.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_project::render_queue::{Channels, EffectsMode, FieldRender, FrameSample, RenderQuality};
use effectcraft_project::{AutoOrient, BitDepth, Comp, FrameBlend, GroupKind, ItemKind, Layer, LayerSource, Property, Quality, Renderer, Sampling, Value};
use effectcraft_raster::{Image, WarpOpts, warp::Warp};
use effectcraft_render::{
    EvalCtx,
    cache::Damage,
    color::{Pipe, PxRect},
    disk_cache::Hash128,
};
use effectcraft_time::Tick;

use crate::{Job, plan::ExportPlan};

const MAX_FRAMES: u64 = 64;
const MAX_LAYERS: usize = 16;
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
        let count = valid_frames.end.checked_sub(valid_frames.start)?;
        let comp = job.project.comp(job.comp)?;
        if !(1..=MAX_FRAMES).contains(&count) || !eligible(job, comp) {
            return None;
        }
        let plan = ExportPlan::compile(job).ok()?;
        let size = (comp.width, comp.height);
        if plan.requested_size() != size || plan.coded_size() != size || plan.render_depth() != BitDepth::Bpc8 {
            return None;
        }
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
    pub(crate) fn holds_batch(job: &'a Job<'_>, reference: u64, frames: &[u64]) -> bool {
        let Some(&first) = frames.first() else { return false };
        if frames.len() > MAX_FRAMES as usize || frames.windows(2).any(|pair| pair[0].checked_add(1) != Some(pair[1])) {
            return false;
        }
        let Some(end) = first.checked_add(frames.len() as u64) else { return false };
        let Some(proof) = Self::new(job, reference, first..end) else { return false };
        // Decline every changed Tint, even one behind a fixed cover.
        if proof.planes.iter().any(|p| p.changed_tint.is_some()) {
            return false;
        }
        match proof.damage() {
            Damage::Whole => false,
            Damage::Nothing => true,
            // Outside the union no footprint or input changed. Inside, require
            // the same opaque owner over both vacated and newly occupied pixels.
            Damage::Rect(r) => proof.tile(r).is_some_and(|tile| {
                tile.kind() == Kind::Identical && frames.iter().all(|&k| tile.exact_source(k) == Some(r))
            }),
        }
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
    let settings = job.settings;
    let color = &job.project.settings;
    let rate = comp.frame_rate;
    job.accel.is_none()
        && job.expr.is_none()
        && job.options.hardware.is_none()
        && job.options.kept.is_none()
        && job.options.caches.is_none()
        && job.project.item(job.comp).is_some_and(|i| i.proxy.is_none())
        && !job.output.crop.enabled
        && !job.output.resize.enabled
        && job.output.channels == Channels::Rgb
        && !job.output.format.is_audio_only()
        && settings.quality == RenderQuality::Best
        && settings.field_render == FieldRender::Off
        && settings.effects == EffectsMode::Current
        && settings.resolution == 1.0
        && settings.effective_scale(comp) == 1.0
        && color.bit_depth == BitDepth::Bpc8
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
        && (1..=MAX_LAYERS).contains(&comp.layers.len())
}

struct Source<'a> {
    layer: &'a Layer,
    size: (u32, u32),
    amount: Option<&'a Property>,
}

impl<'a> Source<'a> {
    fn read(job: &Job<'_>, layer: &'a Layer, hash: &mut Hash128) -> Option<Self> {
        let LayerSource::Solid { item } = layer.source else { return None };
        let source = job.project.item(item)?;
        let ItemKind::Solid(solid) = &source.kind else { return None };
        let sw = &layer.switches;
        if source.proxy.is_some()
            || solid.pixel_aspect != 1.0
            || solid.width == 0
            || solid.height == 0
            // Stay below the renderer's solid_size downscaling threshold.
            || u64::from(solid.width) * u64::from(solid.height) > 16_000_000
            || !solid.color.iter().all(|c| c.to_bits() <= 1.0_f32.to_bits())
            || !layer.has_video()
            || sw.solo
            || sw.guide
            || sw.collapse
            || sw.adjustment
            || sw.motion_blur
            || sw.frame_blend != FrameBlend::Off
            || sw.quality != Quality::Best
            || sw.sampling != Sampling::Bilinear
            || layer.is_3d()
            || layer.parent.is_some()
            || layer.track_matte.is_some()
            || layer.auto_orient != AutoOrient::Off
            || layer.blend_mode != WarpOpts::default().mode
            || layer.preserve_transparency
            || layer.environment
            || layer.environment_background
            || layer.stretch != 100.0
            || !plain_properties(layer)
        {
            return None;
        }
        hash.write_u64(layer.id.0);
        hash.write_u64(item.0);
        for c in solid.color {
            hash.write(&c.to_bits().to_le_bytes());
        }
        let amount = pointwise_stack(layer, hash)?;
        Some(Self { layer, size: (solid.width, solid.height), amount })
    }

    fn sample(&self, ctx: &EvalCtx<'_>, canvas: PxRect, hash: &mut Hash128) -> Option<(PxRect, f64)> {
        let layer = self.layer;
        ctx.time.0.checked_sub(layer.start_time.0)?;
        if !layer.is_active_at(ctx.time) || ctx.opacity(layer) != 1.0 {
            return None;
        }
        // A unit-scale solid has zero buffer offset. At full resolution this
        // is the rasterizer's actual matrix, including anchor and pixel aspect.
        let matrix = ctx.layer_to_comp(layer).0;
        let inv = matrix.inverse()?;
        let x = matrix.0[0][2];
        let y = matrix.0[1][2];
        if matrix.0 != [[1.0, 0.0, x], [0.0, 1.0, y], [0.0, 0.0, 1.0]]
            || !(0.0..=f64::from(canvas.x1)).contains(&x)
            || !(0.0..=f64::from(canvas.y1)).contains(&y)
            || !Warp::<Box<Image>>::is_copy(&inv, &WarpOpts::default())
        {
            return None;
        }
        let (x0, y0) = (x as u32, y as u32);
        let rect = PxRect { x0, y0, x1: x0.checked_add(self.size.0)?, y1: y0.checked_add(self.size.1)? };
        if !inside(rect, canvas) {
            return None;
        }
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

fn plain_properties(layer: &Layer) -> bool {
    let root = &layer.props;
    if !matches!(root.kind, GroupKind::Plain) || root.children.len() != 4 {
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
    use effectcraft_project::render_queue::{OutputModule, RenderSettings};
    use effectcraft_project::{Keyframe, Project, Solid, build};
    use effectcraft_time::FrameRate;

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
        tint.get_mut("amount").unwrap().keys = vec![
            Keyframe::new(rate.tick_of(5), Value::Scalar(0.0)),
            Keyframe::new(rate.tick_of(6), Value::Scalar(100.0)),
        ];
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
            Certifier::holds_batch(&job, reference, frames)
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
