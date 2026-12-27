//! Event boundaries for long runs of independent generated artwork.
//! No bit mask or per-frame pose table. The movie caller owns codec eligibility.

use std::ops::Range;
use std::sync::Mutex;

use effectcraft_project::keyframe::{Interp, spatial_tangents};
use effectcraft_project::render_queue::OutputFormat;
use effectcraft_project::{Property, Value};

use super::{
    BitDepth, Comp, ExportPlan, ItemKind, Job, LayerSource, Tick, cancelled, fixed_filters, fixed_shape, fixed_title, generated_canvas, independent,
    soundtrack, transform_properties,
};

pub(crate) struct StillSpans<'a> {
    comp: &'a Comp,
    gop_picture: bool,
    // One complete intersection for this immutable composition. A hit
    // proves only time invariance, never permission to use a saved picture.
    last: Mutex<Range<Tick>>,
    #[cfg(test)]
    pub(crate) proof_walks: std::sync::atomic::AtomicUsize,
}

struct OpacityPlateau {
    value: f64,
    from: Option<Tick>,
    to: Option<Tick>,
}

/// Segment n has n keys at or before the sample. Segments zero and
/// keys.len() are the constant tails. Check every intervening segment,
/// since equal keys can bracket a pulse or a temporal Bezier excursion.
fn opacity_plateau(property: &Property, local: Tick) -> Option<OpacityPlateau> {
    let keys = &property.keys;
    if keys.is_empty() {
        let Value::Scalar(value) = property.value else { return None };
        return Some(OpacityPlateau { value, from: None, to: None });
    }
    let here = keys.partition_point(|key| key.time <= local);
    let Value::Scalar(value) = keys.get(here.saturating_sub(1))?.value else { return None };
    let matches = |n: usize| {
        let left = &keys[n.saturating_sub(1)];
        let same = |v: &Value| matches!(v, Value::Scalar(x) if x.to_bits() == value.to_bits());
        if !same(&left.value) {
            return false;
        }
        if n == 0 || n == keys.len() || left.out_interp == Interp::Hold {
            return true;
        }
        // The evaluator treats incoming Hold as linear. Only an outgoing
        // Hold freezes a segment whose destination has a different value.
        left.out_interp == Interp::Linear
            && keys[n].in_interp != Interp::Bezier
            && value.to_bits() != (-0.0_f64).to_bits()
            && same(&keys[n].value)
    };
    if !matches(here) {
        return None;
    }
    let (mut first, mut last) = (here, here);
    while first > 0 && matches(first - 1) {
        first -= 1;
    }
    while last < keys.len() && matches(last + 1) {
        last += 1;
    }
    Some(OpacityPlateau { value, from: first.checked_sub(1).map(|i| keys[i].time), to: keys.get(last).map(|k| k.time) })
}

/// The transform schema has already ruled out expressions, muted keys and
/// nonfinite values. A linear scalar uses a + (b - a) * t. A position can
/// instead leave and return to the same point along a curved path.
fn constant_segment(property: &Property, left: usize) -> bool {
    let keys = &property.keys;
    let Some([a, b, ..]) = keys.get(left..) else { return false };
    if a.out_interp == Interp::Hold {
        return true;
    }
    if a.out_interp != Interp::Linear || b.in_interp != Interp::Linear {
        return false;
    }
    // Even adding a zero delta can change the sign of negative zero.
    let same = |x: f64, y: f64| x.to_bits() == y.to_bits() && x.to_bits() != (-0.0_f64).to_bits();
    match (&a.value, &b.value) {
        (Value::Scalar(x), Value::Scalar(y)) => same(*x, *y),
        (Value::Vec3(x), Value::Vec3(y)) => {
            x.iter().zip(y).all(|(&u, &v)| same(u, v))
                && (!property.spatial || (spatial_tangents(keys, left).1 == [0.0; 3] && spatial_tangents(keys, left + 1).0 == [0.0; 3]))
        }
        _ => false,
    }
}

impl<'a> StillSpans<'a> {
    pub(crate) fn new(job: &Job<'_>, comp: &'a Comp) -> Option<Self> {
        if job.output.format != OutputFormat::Hevc {
            return None;
        }
        Self::compile(job, comp)
    }

    /// Only the picture is shared across passes. No packet, clock or codec state is reused.
    pub(crate) fn for_gop(job: &Job<'a>) -> Option<Self> {
        Some(Self { gop_picture: true, ..Self::gop_canvas(job)? })
    }

    fn gop_canvas(job: &Job<'a>) -> Option<Self> {
        let comp = job.project.comp(job.comp)?;
        if !matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
            || job.options.staged_timeline
            || !comp.width.is_multiple_of(2)
            || !comp.height.is_multiple_of(2)
        {
            return None;
        }
        Self::compile(job, comp)
    }

    fn compile(job: &Job<'_>, comp: &'a Comp) -> Option<Self> {
        if !(1..=64).contains(&comp.layers.len()) || !generated_canvas(job, comp) || job.project.settings.bit_depth != BitDepth::Bpc8 {
            return None;
        }
        let plan = ExportPlan::compile(job).ok()?;
        let size = (comp.width, comp.height);
        if plan.requested_size() != size || plan.coded_size() != size || plan.render_depth() != BitDepth::Bpc8 {
            return None;
        }
        let mut picture = false;
        for (i, layer) in comp.layers.iter().enumerate() {
            if cancelled(job.options.stop) || comp.layers.iter().take(i).any(|l| l.id == layer.id) {
                return None;
            }
            // Both callers certify pictures only. Require real sound-only
            // footage, not just a muted video switch. Every other layer must
            // independently pass the no-matte, no-parent and filter checks.
            if soundtrack(job, layer) {
                continue;
            }
            if !independent(layer) || !transform_properties(layer, true, true) || !fixed_filters(layer.effects()?) {
                return None;
            }
            match layer.source {
                LayerSource::Solid { item } => {
                    let source = job.project.item(item)?;
                    let ItemKind::Solid(s) = &source.kind else { return None };
                    if source.proxy.is_some() || s.width == 0 || s.height == 0 || s.pixel_aspect != 1.0 || !s.color.iter().all(|v| (0.0..=1.0).contains(v)) {
                        return None;
                    }
                }
                LayerSource::Shape if fixed_shape(layer.props.sub("contents")?, 8, &mut 256) => {}
                LayerSource::Text if fixed_title(job, comp, layer) => {}
                _ => return None,
            }
            // The whole job clock must map to layer time without saturation.
            0_i64.checked_sub(layer.start_time.0)?;
            comp.duration.0.checked_sub(layer.start_time.0)?;
            picture = true;
        }
        picture.then_some(Self {
            comp,
            gop_picture: false,
            last: Mutex::new(Tick::ZERO..Tick::ZERO),
            #[cfg(test)]
            proof_walks: Default::default(),
        })
    }

    /// Exclusive limit of a constant interval starting at `at`. Returning
    /// `at` itself declines a moving segment, even if its endpoints agree.
    pub(crate) fn until(&self, at: Tick) -> Option<Tick> {
        Some(self.interval(at)?.end)
    }

    /// Intersect each layer's half-open interval so a sparse pass can also
    /// reuse a later reference. Never round key boundaries to output frames.
    pub(crate) fn interval(&self, at: Tick) -> Option<Range<Tick>> {
        if at < Tick::ZERO || at >= self.comp.duration {
            return None;
        }
        // Never serialize parallel passes on a proof walk. On contention
        // either worker may recompute or replace the hint independently.
        if let Ok(last) = self.last.try_lock()
            && last.contains(&at)
        {
            return Some(last.clone());
        }
        #[cfg(test)]
        self.proof_walks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut start = Tick::ZERO;
        let mut end = self.comp.duration;
        for layer in &self.comp.layers {
            if matches!(layer.source, LayerSource::Footage { .. }) {
                continue; // Only an independent soundtrack passed validation.
            }
            if at < layer.in_point {
                end = end.min(layer.in_point);
                continue;
            }
            if at >= layer.out_point {
                start = start.max(layer.out_point);
                continue;
            }
            start = start.max(layer.in_point);
            end = end.min(layer.out_point);
            // Independent layers have 100% stretch. Key times are layer-relative.
            let local = layer.layer_time(at);
            let transform = layer.transform()?;
            if self.gop_picture {
                let Some(alpha) = opacity_plateau(transform.get("opacity")?, local) else { return Some(at..at) };
                if let Some(from) = alpha.from {
                    start = start.max(Tick(layer.start_time.0.saturating_add(from.0)));
                }
                if let Some(to) = alpha.to {
                    end = end.min(Tick(layer.start_time.0.checked_add(to.0)?));
                }
                // At zero the CPU compositor skips this non-adjustment
                // layer before placement. Compilation ruled out all matte,
                // parent and effect links. Keep both trims and the reveal.
                if alpha.value.to_bits() == 0.0_f64.to_bits() {
                    continue;
                }
            }
            for node in &transform.children {
                let property = node.as_prop()?;
                let keys = &property.keys;
                if keys.is_empty() || (self.gop_picture && property.match_id == "opacity") {
                    continue;
                }
                let next = keys.partition_point(|key| key.time <= local);
                if next > 0 {
                    // An earlier key below the tick range cannot shorten the
                    // interval inside the composition.
                    start = start.max(Tick(layer.start_time.0.saturating_add(keys[next - 1].time.0)));
                }
                let Some(boundary) = keys.get(next) else { continue };
                if next != 0 && !constant_segment(property, next - 1) {
                    return Some(at..at);
                }
                end = end.min(Tick(layer.start_time.0.checked_add(boundary.time.0)?));
            }
        }
        if let Ok(mut last) = self.last.try_lock() {
            *last = start..end;
        }
        Some(start..end)
    }
}
