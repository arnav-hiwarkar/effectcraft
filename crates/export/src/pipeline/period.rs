//! Exact input equality within one immutable export. The caller owns codec and packet eligibility.

mod cycle;

use std::sync::atomic::Ordering;

use effectcraft_color::BlendMode;
use effectcraft_project::render_queue::FrameSample;
use effectcraft_project::{Comp, GroupKind, ItemKind, Layer, LayerSource, Property, Renderer, Value};
use effectcraft_render::EvalCtx;

use super::Cx;

const MAX_FRAMES: u64 = 4096;
const MAX_SEED: u64 = 256;
const MAX_LAYERS: usize = 8;

/// Cheap common exclusions for the two exact period proofs. In particular
/// an ordinary footage export should never claim packet storage just to
/// learn that neither proof can describe its pictures. Splice and ProRes
/// use different certificates and do not pass through this filter.
pub(crate) fn period_candidate(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32) -> bool {
    let k = u64::from(keyint);
    (1..=MAX_SEED).contains(&k)
        && (2..=65_536).contains(&(total / k))
        && job.project.settings.bit_depth == effectcraft_project::BitDepth::Bpc8
        && (1..=64).contains(&comp.layers.len())
        && !job.output.crop.enabled
        && job.frame_times.is_none()
        && comp.layers.iter().all(|layer| match layer.source {
            LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text => true,
            LayerSource::Footage { item } => job.project.item(item).is_some_and(|i| matches!(&i.kind, ItemKind::Footage(f) if !f.has_video && f.has_audio)),
            _ => false,
        })
}

fn transform_input(p: &Property, pos: &Property, opacity: Option<&Property>) -> bool {
    if p.expr.is_some() {
        return false;
    }
    if std::ptr::eq(p, pos) {
        return matches!(p.value, Value::Vec3(_))
            && p.keys.len() <= MAX_FRAMES as usize
            && p.keys.iter().all(|k| !k.muted && matches!(k.value, Value::Vec3(_)));
    }
    if opacity.is_some_and(|alpha| std::ptr::eq(p, alpha)) {
        return matches!(p.value, Value::Scalar(_))
            && p.keys.len() <= MAX_FRAMES as usize
            && p.keys.iter().all(|k| !k.muted && matches!(k.value, Value::Scalar(_)));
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
fn position(layer: &Layer, allow_opacity: bool) -> Option<&Property> {
    let tr = layer.transform()?;
    let pos = tr.get("position")?;
    let opacity = tr.get("opacity")?;
    if !matches!(layer.props.kind, GroupKind::Plain) || layer.props.children.len() > 4 {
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
                std::ptr::eq(g, tr)
                    && g.children.len() <= 8
                    && g.children.iter().all(|n| n.as_prop().is_some_and(|p| transform_input(p, pos, allow_opacity.then_some(opacity))))
            }
            _ => false,
        };
        if !plain {
            return None;
        }
    }
    Some(pos)
}

fn solid(job: &Cx<'_>, layer: &Layer, splice: bool) -> bool {
    let LayerSource::Solid { item } = layer.source else { return false };
    let Some(ItemKind::Solid(s)) = job.project.item(item).map(|i| &i.kind) else { return false };
    s.width > 0
        && s.height > 0
        && s.pixel_aspect.is_finite()
        && s.pixel_aspect > 0.0
        && s.color.iter().all(|c| (0.0..=1.0).contains(c))
        && (layer.blend_mode == BlendMode::Normal || (splice && layer.blend_mode == BlendMode::Screen))
        && (splice || !layer.preserve_transparency)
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

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    PartialCycle,
    WholeCycle,
}

/// Keep open-refusal replay to the original hidden alpha case. The
/// software-only splice planner also understands shutter samples, but a
/// declined external request has not opted into that wider regime.
pub(super) fn fallback_sources(comp: &Comp) -> bool {
    comp.layers.len() <= MAX_LAYERS
        && comp.layers.iter().all(|layer| {
            !layer.switches.motion_blur
                && layer.track_matte.is_none_or(|matte| {
                    let mut sources = comp.layers.iter().filter(|source| source.id == matte.layer);
                    matte.kind == effectcraft_project::MatteKind::Alpha
                        && sources.next().is_some_and(|source| !source.switches.video && source.track_matte.is_none())
                        && sources.next().is_none()
                })
        })
}

fn eligible_interval(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32, splice: bool) -> Option<u64> {
    let k = u64::from(keyint);
    if k == 0 || k > MAX_SEED.min(total / 2) || total > MAX_FRAMES || !running(job) {
        return None;
    }
    if !std::ptr::eq(job.comp()?, comp)
        || job.settings.frame_count(comp) != total
        || job.choice()?.renderer != crate::JobRenderer::Cpu
        || comp.renderer != Renderer::Classic3D
        || comp.essential.is_some()
        || !(1..=MAX_LAYERS).contains(&comp.layers.len())
        || !comp.layers.iter().all(|layer| solid(job, layer, splice) && position(layer, false).is_some())
        || job.project.settings.bit_depth != effectcraft_project::BitDepth::Bpc8
        || !job.generated_gop_source(comp, splice)
    {
        return None;
    }

    Some(k)
}

/// Independent images need just the shortest period, without a packet index.
/// Scratch space belongs to the caller's reservation and is freed before capture.
pub(crate) fn image_period(job: &Cx<'_>, comp: &Comp, total: u64, mut room: usize) -> Option<u64> {
    let interval = eligible_interval(job, comp, total, 1, false)?;
    let period = seed_frames(job, comp, total, interval, Unit::PartialCycle, &mut room)?;
    running(job).then_some(period)
}

/// Long title and card holds need one change boundary per fresh group.
/// Compare the last actual sample with the exclusive end of the source
/// interval. A mixed source already reaches its boundary, so it cannot
/// supply even the immediately following group.
fn still_runs(job: &Cx<'_>, comp: &Comp, total: u64, k: u64, mut room: usize) -> Option<Vec<Hit>> {
    let groups = total.checked_div(k)?;
    if !(2..=65_536).contains(&groups) || k > MAX_FRAMES {
        return None;
    }
    let spans = crate::cert::still::StillSpans::new(job.job, comp)?;
    let mut hits = storage::<Hit>(usize::try_from(groups - 1).ok()?, &mut room)?;
    let mut end = effectcraft_time::Tick::ZERO;
    let mut captured = 0_usize;
    let step = usize::try_from(k).ok()?;
    for group in 0..groups {
        if !running(job) {
            return None;
        }
        let at = group * k;
        let last = job.settings.frame_time(comp, at + k - 1);
        if last < end {
            hits.push(Hit { at, source: captured.checked_sub(step)?, captured });
        } else {
            // Bound the work on uninterrupted motion. Preserve any earlier
            // complete proofs and send the rest down the ordinary path.
            if captured / step >= MAX_FRAMES as usize {
                break;
            }
            end = spans.until(job.settings.frame_time(comp, at))?;
            captured = captured.checked_add(step)?;
        }
    }
    (running(job) && !hits.is_empty()).then_some(hits)
}

/// A loop can begin after an intro or return after an interruption. Only
/// fresh groups can be sources, so there are no chains of replay decisions.
/// The caller selects the proof appropriate to its own storage policy.
pub(crate) fn certified_runs(
    job: &Cx<'_>,
    comp: &Comp,
    total: u64,
    keyint: u32,
    mut room: usize,
    classify: impl Fn(&[u64]) -> Option<crate::cert::ExactBatch>,
) -> Option<Vec<Hit>> {
    let k = u64::from(keyint);
    if k == 0
        || k > total / 2
        || !running(job)
        || job.settings.frame_count(comp) != total
        || job.options.staged_timeline
        || !std::ptr::eq(job.comp()?, comp)
        || !job.options.strict_footage
        || job.frame_times.is_some()
        || job.choice()?.renderer != crate::JobRenderer::Cpu
    {
        return None;
    }
    if total > MAX_FRAMES || k > MAX_SEED || comp.layers.len() > crate::cert::MAX_LAYERS {
        // Private AVC trials use an independent proof and packet policy.
        // Do not substitute the HEVC still-span certificate for that proof.
        if !job.exact_holds || job.output.format != crate::OutputFormat::Hevc {
            return None;
        }
        return still_runs(job, comp, total, k, room);
    }
    let started = web_time::Instant::now();
    let mut hits = storage::<Hit>((total / k - 1) as usize, &mut room)?;
    // Each entry names a timeline start and its absolute fresh packet offset.
    // Eviction affects discovery only. It cannot invalidate an earlier hit.
    let mut sources = [(0_u64, 0_usize); 8];
    let mut used = 1;
    let mut captured = k as usize;
    let mut indices = [0_u64; 64];
    let expired = || !running(job) || started.elapsed() >= std::time::Duration::from_millis(50);
    'group: for group in 1..total / k {
        let at = group * k;
        let mut candidates = sources;
        let mut remaining = used;
        let mut offset = 0;
        while remaining > 0 && offset < k {
            if expired() {
                break 'group;
            }
            // Slots are meaningful only inside one classification. Include
            // the destination and every survivor together. As references
            // drop out we can prove longer runs in the same scratch space.
            let count = (indices.len() / (remaining + 1)).min((k - offset) as usize);
            let frames = &mut indices[..count * (remaining + 1)];
            for (row, chunk) in frames.chunks_exact_mut(count).enumerate() {
                let start = if row == 0 { at } else { candidates[row - 1].0 };
                for (i, frame) in chunk.iter_mut().enumerate() {
                    *frame = start + offset + i as u64;
                }
            }
            let Some(batch) = classify(frames) else { break 'group };
            if expired() || batch.slots.len() != frames.len() {
                break 'group;
            }
            let (destination, references) = batch.slots.split_at(count);
            remaining = 0;
            for (i, slots) in references.chunks_exact(count).enumerate() {
                if slots == destination {
                    candidates[remaining] = candidates[i];
                    remaining += 1;
                }
            }
            offset += count as u64;
        }
        if remaining > 0 {
            hits.push(Hit { at, source: candidates[0].1, captured });
        } else {
            sources.rotate_right(1);
            sources[0] = (at, captured);
            used = (used + 1).min(sources.len());
            captured += k as usize;
        }
    }
    (running(job) && !hits.is_empty()).then_some(hits)
}

// Eligibility has already ruled out every other animated property.
fn moving_shutter(layer: &Layer) -> bool {
    layer.switches.motion_blur && layer.transform().and_then(|tr| tr.get("position")).is_some_and(Property::is_animated)
}

/// Frame centers have already matched across the entire stack. Only the animated
/// solid transforms can change during exposure. Include hidden matte providers.
/// A stream of unequal shutters with identical centers can otherwise make this
/// search quadratic. Stop discovering hits when the comparison budget runs out.
fn same_shutters(
    job: &Cx<'_>,
    comp: &Comp,
    renderer: &effectcraft_render::Renderer<'_>,
    source: u64,
    at: u64,
    k: u64,
    remaining: &mut u64,
) -> Option<bool> {
    for offset in 0..k {
        if !running(job) {
            return None;
        }
        let FrameSample::Progressive(a) = job.settings.sample(comp, source + offset) else { return None };
        let FrameSample::Progressive(b) = job.settings.sample(comp, at + offset) else { return None };
        let ctx = EvalCtx::new(&job.project, job.job.comp, comp, a);
        for layer in &comp.layers {
            if moving_shutter(layer) {
                *remaining = remaining.checked_sub(1)?;
                if !renderer.same_solid_placement(&ctx, layer, b) {
                    return Some(false);
                }
            }
        }
    }
    Some(true)
}

/// A fixed native title or card needs no per-frame pose table. The certificate
/// bounds the *whole* interval, including hidden changes between equal endpoints.
/// Keep the last partial GOP out of both the proof and the replay schedule.
fn fixed_period(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32) -> Option<u64> {
    let k = u64::from(keyint);
    if job.output.format != crate::OutputFormat::Hevc
        || !(1..=MAX_SEED).contains(&k)
        || !(2..=65_536).contains(&(total / k))
        || !job.options.strict_footage
        || job.options.staged_timeline
        || job.frame_times.is_some()
        || job.choice()?.renderer != crate::JobRenderer::Cpu
        || !std::ptr::eq(job.comp()?, comp)
        || job.settings.frame_count(comp) != total
        || !running(job)
    {
        return None;
    }
    let spans = crate::cert::still::StillSpans::new(job.job, comp)?;
    let start = job.settings.frame_time(comp, 0);
    let last = job.settings.frame_time(comp, total - total % k - 1);
    (start >= effectcraft_time::Tick::ZERO && last >= start && last < spans.until(start)?).then_some(k)
}

/// An ordered list of complete groups to replay. Gaps (including any short tail)
/// are made normally. No entry can name a picture in a future fresh run.
pub(crate) fn plan(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32, splice: bool, mut room: usize) -> Option<Vec<Hit>> {
    if !splice && let Some(k) = fixed_period(job, comp, total, keyint) {
        return cycle_hits(job, total - total % k, k, k, room);
    }
    let Some(k) = eligible_interval(job, comp, total, keyint, splice) else {
        if !splice || !job.exact_holds {
            return None;
        }
        return certified_runs(job, comp, total, keyint, room, |frames| crate::cert::ExactBatch::for_splice(job, frames));
    };
    if splice {
        return splice_hits(job, comp, total, k, room, |layer, i| sample(job, comp, layer, i));
    }
    // HEVC's closed groups restart at an IDR. End the proof at the last
    // complete group and let the ordinary fresh run encode any short tail.
    // A final partial *cycle* can still contain complete, reusable groups.
    let (end, unit) = if job.output.format == crate::OutputFormat::Hevc {
        (total - total % k, Unit::PartialCycle)
    } else {
        (total, Unit::WholeCycle)
    };
    let period = seed_frames(job, comp, end, k, unit, &mut room)?;
    cycle_hits(job, end, k, period, room)
}

fn cycle_hits(job: &Cx<'_>, end: u64, k: u64, period: u64, mut room: usize) -> Option<Vec<Hit>> {
    let mut hits = storage::<Hit>(usize::try_from((end - period) / k).ok()?, &mut room)?;
    for at in (period..end).step_by(k as usize) {
        hits.push(Hit { at, source: (at % period) as usize, captured: period as usize });
    }
    (running(job) && !hits.is_empty()).then_some(hits)
}

/// Unlike the 8-bit GOP proof, a solid master may animate opacity. Compare
/// its actual scalar bits alongside position and visibility before packing.
/// Depth and alpha interpretation stay fixed for the entire MOV.
pub(crate) fn master_candidate(job: &Cx<'_>, comp: &Comp, total: u64) -> bool {
    if !(3..=MAX_FRAMES).contains(&total)
        || job.comp().is_none_or(|c| !std::ptr::eq(c, comp))
        || job.settings.frame_count(comp) != total
        || job.settings.field_render != effectcraft_project::render_queue::FieldRender::Off
        || job.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu)
        || comp.renderer != Renderer::Classic3D
        || comp.essential.is_some()
        || !(1..=MAX_LAYERS).contains(&comp.layers.len())
        || !comp.layers.iter().all(|layer| solid(job, layer, false) && position(layer, true).is_some())
        || !job.generated_gop_source(comp, false)
    {
        return false;
    }
    comp.layers.iter().any(|layer| {
        layer.props.any_prop(&mut |p| p.is_animated()) || layer.in_point > effectcraft_time::Tick::ZERO || layer.out_point < comp.duration
    })
}

pub(crate) fn master_hits(job: &Cx<'_>, comp: &Comp, total: u64, room: usize) -> Option<Vec<Hit>> {
    let started = web_time::Instant::now();
    let hits = splice_hits(job, comp, total, 1, room, |layer, i| {
        // Poll the clock at block boundaries. Cancellation and render
        // integrity are checked separately on every sample.
        if i != 0 && i.is_multiple_of(64) && started.elapsed() >= std::time::Duration::from_millis(50) {
            return None;
        }
        let FrameSample::Progressive(t) = job.settings.sample(comp, i) else { return None };
        let ctx = EvalCtx::new(&job.project, job.job.comp, comp, t);
        let tr = layer.transform()?;
        let Value::Vec3(pos) = ctx.value(layer, tr.get("position")?) else { return None };
        let Value::Scalar(alpha) = ctx.value(layer, tr.get("opacity")?) else { return None };
        (alpha.is_finite() && pos.iter().all(|x| x.is_finite())).then(|| (layer.is_active_at(t), pos.map(f64::to_bits), alpha.to_bits()))
    })?;
    // Ordinary adjacent holds already share a packet. Avoid splitting the
    // render window for a handful of hits or for a single static picture.
    (hits.len() * 2 >= total as usize && hits.iter().any(|h| h.source + 1 < h.captured)).then_some(hits)
}

fn splice_hits<T: Copy + PartialEq>(
    job: &Cx<'_>,
    comp: &Comp,
    total: u64,
    k: u64,
    mut room: usize,
    read: impl Fn(&Layer, u64) -> Option<T>,
) -> Option<Vec<Hit>> {
    let mut hits = storage::<Hit>((total / k) as usize, &mut room)?;
    // Compare entire groups, frame-major then layer-major, including inactive layers.
    // Append a candidate after the dictionary. Only a miss advances the window.
    let layers = comp.layers.len();
    let width = (k as usize).checked_mul(layers)?;
    // The proof window can wrap independently of the packet dictionary.
    // A hit recorded before eviction must still name the original fresh
    // mux offset. Replaying a group neither advances nor refreshes a slot.
    let slots = (MAX_SEED / k) as usize;
    // A shutter must be evaluated on the source timeline. Packet offsets
    // alone lose that time as soon as an earlier group was replayed.
    let mut sources = storage::<(usize, u64)>(slots, &mut room)?;
    let mut inputs = storage::<T>((slots + 1).checked_mul(width)?, &mut room)?;
    let mut history = cycle::History::new(comp, total, k, slots, &mut room);
    let shutter = (comp.enable_motion_blur && comp.layers.iter().any(moving_shutter)).then(|| job.renderer_on(crate::JobRenderer::Cpu));
    let mut remaining = 2 * MAX_FRAMES;
    let mut fresh = 0;
    'groups: for group in 0..total / k {
        let at = group * k;
        let start = inputs.len();
        for i in at..at + k {
            if !running(job) {
                return None;
            }
            for layer in &comp.layers {
                inputs.push(read(layer, i)?);
            }
        }
        let (dictionary, candidate) = inputs.split_at(start);
        for (&(source, time), prior) in sources.iter().zip(dictionary.chunks_exact(width)) {
            if prior != candidate {
                continue;
            }
            if let Some(renderer) = &shutter {
                match same_shutters(job, comp, renderer, time, at, k, &mut remaining) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => break 'groups,
                }
            }
            hits.push(Hit { at, source, captured: fresh });
            inputs.truncate(start);
            continue 'groups;
        }
        if let Some(history) = &mut history {
            history.record(candidate);
        }
        if sources.len() == slots {
            let slot = (fresh / k as usize) % slots;
            sources[slot] = (fresh, at);
            inputs.copy_within(start.., slot * width);
            inputs.truncate(start);
        } else {
            sources.push((fresh, at));
        }
        fresh += k as usize;
    }
    if let Some(history) = history {
        history.replay(&mut hits);
    }
    (running(job) && !hits.is_empty()).then_some(hits)
}

/// Each candidate contains whole units. When a partial final cycle is
/// allowed, every frame in that suffix must still match the prefix.
fn seed_frames(job: &Cx<'_>, comp: &Comp, total: u64, k: u64, unit: Unit, room: &mut usize) -> Option<u64> {
    if !total.is_multiple_of(k) {
        return None;
    }
    let limit = MAX_SEED.min(total / 2);
    let mut periods = storage::<u64>((limit / k) as usize, room)?;
    periods.extend((1..=limit / k).map(|n| n * k).filter(|&p| unit == Unit::PartialCycle || total.is_multiple_of(p)));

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
    fn a_trim_creates_new_master_poses_and_motion_blur_disables_the_proof() {
        use effectcraft_project::render_queue::FieldRender;

        let mut project = Project::default();
        project.settings.bit_depth = effectcraft_project::BitDepth::Bpc16;
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(64, 32, rate, rate.tick_of(12));
        let solid = Solid { color: [0.0, 0.5, 1.0], width: 8, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut blink = build::layer(&mut project, &comp, "Blink", LayerSource::Solid { item }, (8, 8), None);
        blink.props.prop_mut("transform/opacity").unwrap().keys =
            (0..12).map(|i| Keyframe::new(rate.tick_of(i), Value::Scalar(if i % 2 == 0 { 10.0 } else { 90.0 }))).collect();
        let mut trim = build::layer(&mut project, &comp, "Trim", LayerSource::Solid { item }, (8, 8), None);
        trim.out_point = rate.tick_of(6);
        comp.layers.push(blink);
        comp.layers.push(trim);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let plan = |project: &Project, field_render| {
            let job = crate::Job {
                project,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: id,
                settings: &RenderSettings { field_render, ..Default::default() },
                output: &OutputModule::for_format(OutputFormat::ProRes),
                path: "trim.mov",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { strict_footage: true, ..Default::default() },
            };
            let cx = Cx::new(&job);
            let comp = cx.comp()?;
            if !master_candidate(&cx, comp, 12) {
                return None;
            }
            master_hits(&cx, comp, 12, 1 << 20)
        };
        let hits = plan(&project, FieldRender::Off).unwrap();
        assert_eq!(hits.iter().map(|h| (h.at, h.source)).collect::<Vec<_>>(), [(2, 0), (3, 1), (4, 0), (5, 1), (8, 2), (9, 3), (10, 2), (11, 3)]);
        assert!(plan(&project, FieldRender::UpperFirst).is_none());
        project.comp_mut(id).unwrap().layers[0].switches.motion_blur = true;
        assert!(plan(&project, FieldRender::Off).is_none());
    }

    #[test]
    fn held_groups_after_an_intro_skip_a_late_pulse_and_keep_fresh_offsets() {
        // Intro | Hold | Hold | Pulse | Hold | Pulse | short tail. The two
        // pulse groups differ from Hold only in the second proof chunk.
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let k = 35;
        let total = 6 * k + 2;
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(total));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (32, 16), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = layer.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [13.0, 7.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]).into());
        layer.props.prop_mut("transform/opacity").unwrap().keys = (0..total)
            .map(|i| {
                let opacity = match (i / k, i % k) {
                    (0, _) => i as f64,
                    (3 | 5, 33) => 0.0,
                    _ => 100.0,
                };
                Keyframe::new(rate.tick_of(i), Value::Scalar(opacity))
            })
            .collect();
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "hold.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        cx.exact_holds = true;
        let hits = plan(&cx, cx.comp().unwrap(), total as u64, k as u32, true, 1 << 20).unwrap();
        let offsets: Vec<_> = hits.iter().map(|h| (h.at as usize, h.source, h.captured)).collect();
        let k = k as usize;
        assert_eq!(offsets, [(2 * k, k, 2 * k), (4 * k, k, 3 * k), (5 * k, 2 * k, 3 * k)]);
    }

    #[test]
    fn a_returning_group_needs_every_sample_and_an_unexpired_fresh_source() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let k = 17;
        let total = 14 * k + 2;
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(total));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (32, 16), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = layer.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [13.0, 7.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]).into());
        layer.props.prop_mut("transform/opacity").unwrap().keys = (0..total)
            .map(|i| {
                // All groups agree until the last sample. A is still
                // available at group 8, but evicted after the fresh I.
                let id = b"ABCDEFGHAIABIAZ"[(i / k) as usize] - b'A';
                let opacity = if i % k == k - 1 { f64::from(id) * 10.0 } else { 100.0 };
                Keyframe::new(rate.tick_of(i), Value::Scalar(opacity))
            })
            .collect();
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "hold.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        cx.exact_holds = true;
        let hits = plan(&cx, cx.comp().unwrap(), total as u64, k as u32, true, 1 << 20).unwrap();
        let offsets: Vec<_> = hits.iter().map(|h| (h.at as usize, h.source, h.captured)).collect();
        let k = k as usize;
        // I evicts A. Re-encoding A evicts B. Final I and A must
        // reference fresh offsets 8 and 9, never their output positions.
        assert_eq!(offsets, [(8 * k, 0, 8 * k), (12 * k, 8 * k, 11 * k), (13 * k, 9 * k, 11 * k)]);
    }

    #[test]
    fn an_interior_pulse_ends_shape_replay_before_the_changed_group() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(11));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (32, 16), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = layer.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [13.0, 7.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]).into());
        layer.props.prop_mut("transform/opacity").unwrap().keys =
            [(6, 100.0), (7, 0.0), (8, 100.0)].into_iter().map(|(i, v)| Keyframe::new(rate.tick_of(i), Value::Scalar(v))).collect();
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "card.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        cx.exact_holds = true;
        let comp = cx.comp().unwrap();
        let hits = plan(&cx, comp, 11, 3, true, 1 << 20).unwrap();
        assert_eq!(hits.iter().map(|hit| hit.at).collect::<Vec<_>>(), [3]);
        assert!(plan(&cx, comp, 11, 3, false, 1 << 20).is_none());
        // Simulate an interrupted mux. Neither planning nor replay is a disk hit.
        cx.plan_replay(3);
        cx.wrote_replay(1);
        let receipt = cx.timing(1.0, 4);
        assert!(receipt.encoder.contains("planned 3 frames, muxed 1"));
        assert_eq!(receipt.reused_frames, 0);
        assert!(receipt.group_repeats.is_none());
        let replay = receipt.packet_replay.unwrap();
        assert!(replay.muxed_frames < replay.planned_frames);
        assert!(replay.first_miss.is_none(), "an interruption alone does not identify a refused group");
    }

    #[test]
    fn solid_splice_survives_a_long_intro_and_keeps_absolute_fresh_offsets() {
        // Four whole 60-frame groups fit. E evicts A. After the two hits,
        // A evicts B, so B must be fresh before it can be replayed again.
        let order = b"ABCDEEBABBB";
        let k = 60;
        let total = (order.len() - 1) * k + 2;
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(128, 64, rate, rate.tick_of(total as i64));
        let solid = Solid { color: [1.0, 0.0, 0.0], width: 8, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Moving", LayerSource::Solid { item }, (8, 8), None);
        layer.props.prop_mut("transform/position").unwrap().keys = (0..total)
            .map(|i| {
                let x = if i % k == k / 2 { order[i / k] } else { b'A' };
                Keyframe::new(rate.tick_of(i as i64), Value::Vec3([f64::from(x), 32.0, 0.0]))
            })
            .collect();
        comp.layers.push(layer);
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
        let hits = plan(&cx, cx.comp().unwrap(), total as u64, k as u32, true, 1 << 20).unwrap();
        let offsets: Vec<_> = hits.iter().map(|h| (h.at as usize, h.source, h.captured)).collect();
        assert_eq!(offsets, [(5 * k, 4 * k, 5 * k), (6 * k, k, 5 * k), (9 * k, 6 * k, 7 * k)]);
    }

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
        moving.props.prop_mut("transform/position").unwrap().keys =
            motion.iter().enumerate().map(|(i, &x)| Keyframe::new(rate.tick_of(i as i64 + 1), Value::Vec3([f64::from(x), 32.0, 0.0]))).collect();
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod audio;
