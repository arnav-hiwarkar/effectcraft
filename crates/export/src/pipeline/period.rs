//! Exact input equality within one immutable export. The caller owns codec and packet eligibility.

use std::sync::atomic::Ordering;

use effectcraft_project::render_queue::FrameSample;
use effectcraft_project::{Comp, GroupKind, ItemKind, Layer, LayerSource, Property, Renderer, Value};
use effectcraft_render::EvalCtx;

use super::Cx;

const MAX_FRAMES: u64 = 4096;
const MAX_SEED: u64 = 256;
const MAX_LAYERS: usize = 8;

fn transform_input(p: &Property, pos: &Property) -> bool {
    if p.expr.is_some() {
        return false;
    }
    if std::ptr::eq(p, pos) {
        return matches!(p.value, Value::Vec3(_))
            && p.keys.len() <= MAX_FRAMES as usize
            && p.keys.iter().all(|k| !k.muted && matches!(k.value, Value::Vec3(_)));
    }
    if p.is_animated() {
        return false;
    }
    match (p.match_id.as_str(), &p.value) {
        ("anchor" | "scale" | "orientation", Value::Vec3(v)) => v.iter().all(|x| x.is_finite()),
        ("rotationX" | "rotationY" | "rotation", Value::Scalar(x)) => x.is_finite(),
        ("opacity", Value::Scalar(100.0)) => true,
        _ => false,
    }
}

/// Accept only the plain groups of a newly built solid. In particular no styles, remap,
/// Essential Properties, separated dimensions or alternate animated property with the same id.
fn position(layer: &Layer) -> Option<&Property> {
    let tr = layer.transform()?;
    let pos = tr.get("position")?;
    if !matches!(layer.props.kind, GroupKind::Plain) || layer.props.children.len() > 4 || tr.get("opacity").is_none() {
        return None;
    }
    for node in &layer.props.children {
        let g = node.as_group()?;
        if !matches!(g.kind, GroupKind::Plain) {
            return None;
        }
        let plain = match g.match_id.as_str() {
            "masks" | "effects" => g.children.is_empty(),
            "materialOptions" => g.children.len() <= 9 && g.children.iter().all(|n| n.as_prop().is_some_and(|p| p.expr.is_none() && !p.is_animated())),
            "transform" => {
                std::ptr::eq(g, tr) && g.children.len() <= 8 && g.children.iter().all(|n| n.as_prop().is_some_and(|p| transform_input(p, pos)))
            }
            _ => false,
        };
        if !plain {
            return None;
        }
    }
    Some(pos)
}

fn solid(job: &Cx<'_>, layer: &Layer) -> bool {
    let LayerSource::Solid { item } = layer.source else { return false };
    let Some(ItemKind::Solid(s)) = job.project.item(item).map(|i| &i.kind) else { return false };
    s.width > 0
        && s.height > 0
        && s.pixel_aspect.is_finite()
        && s.pixel_aspect > 0.0
        && s.color.iter().all(|c| (0.0..=1.0).contains(c))
        && layer.blend_mode == Default::default() // Normal, excluding time-dependent dissolve.
        && !layer.preserve_transparency
        && !layer.switches.collapse
        && !layer.environment
        && !layer.environment_background
        && layer.stretch.is_finite()
        && layer.stretch != 0.0
}

// Both offsets are in *fresh* mux order. Replaying A in A B A C leaves C at
// dictionary offset 2K, even though it begins at output frame 3K.
pub(crate) struct Hit {
    pub at: u64,
    pub source: usize,
    pub captured: usize,
}

type Sample = (bool, [u64; 3]);

fn running(job: &Cx<'_>) -> bool {
    job.sound() && !job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed))
}

fn sample(job: &Cx<'_>, comp: &Comp, layer: &Layer, i: u64) -> Option<Sample> {
    let FrameSample::Progressive(t) = job.settings.sample(comp, i) else { return None };
    let ctx = EvalCtx::new(&job.project, job.job.comp, comp, t);
    let pos = layer.transform()?.get("position")?;
    let Value::Vec3(v) = ctx.value(layer, pos) else { return None };
    v.iter().all(|x| x.is_finite()).then(|| (layer.is_active_at(t), v.map(f64::to_bits)))
}

// The caller already holds the job and process reservations. Bound each request
// before allocating and charge actual capacity. Scratch dies before packet capture.
fn storage<T>(count: usize, room: &mut usize) -> Option<Vec<T>> {
    if count.checked_mul(size_of::<T>())? > *room {
        return None;
    }
    let mut v = Vec::new();
    v.try_reserve_exact(count).ok()?;
    *room = room.checked_sub(v.capacity().checked_mul(size_of::<T>())?)?;
    Some(v)
}

fn eligible_interval(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32) -> Option<u64> {
    let k = u64::from(keyint);
    if k == 0 || k > MAX_SEED.min(total / 2) || total > MAX_FRAMES || !running(job) {
        return None;
    }
    if !std::ptr::eq(job.comp()?, comp)
        || job.settings.frame_count(comp) != total
        || job.choice()?.renderer != crate::JobRenderer::Cpu
        || job.kept.is_some()
        || job.options.caches.is_some()
        || comp.renderer != Renderer::Classic3D
        || comp.essential.is_some()
        || !(1..=MAX_LAYERS).contains(&comp.layers.len())
        || !comp.layers.iter().all(|layer| solid(job, layer) && position(layer).is_some())
        || !job.gop_hold_source(comp)
    {
        return None;
    }

    Some(k)
}

/// Independent images need just the shortest period, without a packet index.
/// Scratch space belongs to the caller's reservation and is freed before capture.
pub(crate) fn image_period(job: &Cx<'_>, comp: &Comp, total: u64, mut room: usize) -> Option<u64> {
    let interval = eligible_interval(job, comp, total, 1)?;
    let period = seed_frames(job, comp, total, interval, &mut room)?;
    running(job).then_some(period)
}

/// An ordered list of complete groups to replay. Gaps (including any short tail)
/// are made normally. No entry can name a picture in a future fresh run.
pub(crate) fn plan(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32, splice: bool, mut room: usize) -> Option<Vec<Hit>> {
    let k = eligible_interval(job, comp, total, keyint)?;
    let mut hits = storage::<Hit>((total / k) as usize, &mut room)?;
    if splice {
        // Compare entire groups, frame-major then layer-major, including inactive layers.
        // Append a candidate after the dictionary. Only a miss consumes a permanent slot.
        let layers = comp.layers.len();
        let width = (k as usize).checked_mul(layers)?;
        let limit = (MAX_SEED as usize).checked_mul(layers)?;
        let mut inputs = storage::<Sample>(limit.checked_add(width)?, &mut room)?;
        for group in 0..total / k {
            let at = group * k;
            let start = inputs.len();
            for i in at..at + k {
                if !running(job) {
                    return None;
                }
                for layer in &comp.layers {
                    inputs.push(sample(job, comp, layer, i)?);
                }
            }
            let (dictionary, candidate) = inputs.split_at(start);
            if let Some(slot) = dictionary.chunks_exact(width).position(|prior| prior == candidate) {
                hits.push(Hit { at, source: slot * k as usize, captured: start / layers });
                inputs.truncate(start);
            } else if inputs.len() > limit {
                // Stop looking. All later frames, including this miss, stay fresh.
                break;
            }
        }
    } else {
        let period = seed_frames(job, comp, total, k, &mut room)?;
        for at in (period..total).step_by(k as usize) {
            hits.push(Hit { at, source: (at % period) as usize, captured: period as usize });
        }
    }
    (running(job) && !hits.is_empty()).then_some(hits)
}

/// Preserve the original experiment's shortest whole-GOP divisor requirement.
fn seed_frames(job: &Cx<'_>, comp: &Comp, total: u64, k: u64, room: &mut usize) -> Option<u64> {
    if !total.is_multiple_of(k) {
        return None;
    }
    let limit = MAX_SEED.min(total / 2);
    let mut periods = storage::<u64>((limit / k) as usize, room)?;
    periods.extend((1..=limit / k).map(|n| n * k).filter(|&p| total.is_multiple_of(p)));

    let mut prefix = storage::<Sample>(limit as usize, room)?;
    for layer in &comp.layers {
        prefix.clear();
        for i in 0..total {
            if !running(job) {
                return None;
            }
            let input = sample(job, comp, layer, i)?;
            periods.retain(|&p| i < p || prefix.get((i % p) as usize) == Some(&input));
            if periods.is_empty() {
                return None;
            }
            if i < limit {
                prefix.push(input);
            }
        }
    }
    periods.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_keyframe::Keyframe;
    use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{Project, Solid, build};
    use effectcraft_render::NoFootage;
    use effectcraft_time::FrameRate;

    #[test]
    fn shuffled_hits_use_fresh_offsets_and_compare_interior_frames_and_activation() {
        // ABC | DEF | ABC | AXC | DEF | AXC | ABC (second layer trims out) | AB
        let motion = b"ABCDEFABCAXCDEFAXCABCAB";
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(128, 64, rate, rate.tick_of(motion.len() as i64 + 1));
        comp.work_area.0 = rate.tick_of(1);
        let solid = Solid { color: [1.0, 0.0, 0.0], width: 8, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut moving = build::layer(&mut project, &comp, "Moving", LayerSource::Solid { item }, (8, 8), None);
        moving.props.prop_mut("transform/position").unwrap().keys = motion
            .iter()
            .enumerate()
            .map(|(i, &x)| Keyframe::new(rate.tick_of(i as i64 + 1), Value::Vec3([f64::from(x), 32.0, 0.0])))
            .collect();
        comp.layers.push(moving);
        let mut trimmed = build::layer(&mut project, &comp, "Trimmed", LayerSource::Solid { item }, (8, 8), None);
        trimmed.out_point = rate.tick_of(1 + 19);
        comp.layers.push(trimmed);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let total = motion.len() as u64;
        let hits = plan(&cx, comp, total, 3, true, 1 << 20).unwrap();
        let offsets: Vec<_> = hits.iter().map(|h| (h.at, h.source, h.captured)).collect();
        assert_eq!(offsets, [(6, 0, 6), (12, 3, 9), (15, 6, 9)]);
        assert!(plan(&cx, comp, total, 3, false, 1 << 20).is_none());
    }
}
