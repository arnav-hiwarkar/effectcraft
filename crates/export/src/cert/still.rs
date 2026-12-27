//! Event boundaries for long runs of independent generated artwork.
//! No bit mask or per-frame pose table. The movie caller owns codec eligibility.

use effectcraft_project::keyframe::Interp;
use effectcraft_project::render_queue::OutputFormat;

use super::{
    BitDepth, Comp, ExportPlan, ItemKind, Job, LayerSource, Tick, cancelled, fixed_filters, fixed_shape, fixed_title, generated_canvas, independent,
    soundtrack, transform_properties,
};

pub(crate) struct StillSpans<'a>(&'a Comp);

impl<'a> StillSpans<'a> {
    pub(crate) fn new(job: &Job<'_>, comp: &'a Comp) -> Option<Self> {
        if job.output.format != OutputFormat::Hevc {
            return None;
        }
        Self::compile(job, comp, true, BitDepth::Bpc8)
    }

    /// Only a reason to compare complete Main10 inputs. The byte-render
    /// proofs used to omit drawing and whole groups remain separate.
    pub(crate) fn for_deep_comparison(job: &Job<'_>, comp: &'a Comp) -> Option<Self> {
        let depth = job.project.settings.bit_depth;
        if depth == BitDepth::Bpc8 || job.output.format != OutputFormat::Hevc || job.output.codec.profile.bit_depth() != 10 {
            return None;
        }
        Self::compile(job, comp, true, depth)
    }

    /// Only the picture is shared across passes. No packet, clock or codec state is reused.
    pub(crate) fn for_gop(job: &Job<'a>) -> Option<Self> {
        let comp = job.project.comp(job.comp)?;
        if !matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
            || job.options.staged_timeline
            || !comp.width.is_multiple_of(2)
            || !comp.height.is_multiple_of(2)
        {
            return None;
        }
        Self::compile(job, comp, false, BitDepth::Bpc8)
    }

    fn compile(job: &Job<'_>, comp: &'a Comp, allow_soundtrack: bool, depth: BitDepth) -> Option<Self> {
        if !(1..=64).contains(&comp.layers.len()) || !generated_canvas(job, comp) || job.project.settings.bit_depth != depth {
            return None;
        }
        let plan = ExportPlan::compile(job).ok()?;
        let size = (comp.width, comp.height);
        if plan.requested_size() != size || plan.coded_size() != size || plan.render_depth() != depth {
            return None;
        }
        let mut picture = false;
        for (i, layer) in comp.layers.iter().enumerate() {
            if cancelled(job.options.stop) || comp.layers.iter().take(i).any(|l| l.id == layer.id) {
                return None;
            }
            if allow_soundtrack && soundtrack(job, layer) {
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
        picture.then_some(Self(comp))
    }

    /// Exclusive limit of a constant interval starting at `at`. Returning
    /// `at` itself declines a moving segment, even if its endpoints agree.
    pub(crate) fn until(&self, at: Tick) -> Option<Tick> {
        Some(self.interval(at)?.end)
    }

    /// Intersect each layer's half-open interval so a sparse pass can also
    /// reuse a later reference. An interpolated segment grants no interval.
    pub(crate) fn interval(&self, at: Tick) -> Option<std::ops::Range<Tick>> {
        let mut start = Tick::ZERO;
        let mut end = self.0.duration;
        for layer in &self.0.layers {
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
            for node in &layer.transform()?.children {
                let keys = &node.as_prop()?.keys;
                let next = keys.partition_point(|key| key.time <= local);
                if next > 0 {
                    // An earlier key below the tick range cannot shorten the
                    // interval inside the composition.
                    start = start.max(Tick(layer.start_time.0.saturating_add(keys[next - 1].time.0)));
                }
                let Some(boundary) = keys.get(next) else { continue };
                if next != 0 && keys[next - 1].out_interp != Interp::Hold {
                    return Some(at..at);
                }
                end = end.min(Tick(layer.start_time.0.checked_add(boundary.time.0)?));
            }
        }
        Some(start..end)
    }
}
