//! Exact classes for a recurring generated movie, at its own raster scale.
//! Ordinary movie and splice proofs still decline all blurred layers.

use effectcraft_project::render_queue::FrameSample;
use effectcraft_render::EvalCtx;

use super::{BitDepth, ExactBatch, ExportPlan, MAX_LAYERS, MovieProof, cancelled, generated_settings};
use crate::{Cx, JobRenderer};

impl ExactBatch {
    /// First split on the complete center pose, without any native-grid
    /// visibility shortcut. Then split again on every ordered shutter matrix.
    /// A shared center, equal endpoints or equal travel cannot prove equality.
    pub(crate) fn for_cycle(cx: &Cx<'_>, frames: &[u64], limit: usize, ready: &impl Fn() -> bool) -> Option<Self> {
        let job = cx.job;
        let comp = cx.comp()?;
        if !(1..=MAX_LAYERS).contains(&comp.layers.len())
            || !(0.01..=1.0).contains(&job.settings.resolution)
            || job.output.resize.enabled
            || job.project.settings.bit_depth != BitDepth::Bpc8
            || cx.choice()?.renderer != JobRenderer::Cpu
            || !generated_settings(job, comp)
        {
            return None;
        }
        let plan = ExportPlan::compile(job).ok()?;
        if plan.render_depth() != BitDepth::Bpc8 {
            return None;
        }
        let mut batch = Self::classify(job, comp, plan, None, frames, MovieProof::CycleCenters)?;
        if batch.draw.len() > limit {
            return None;
        }

        let blurred = || comp.layers.iter().filter(|l| l.switches.motion_blur);
        let count = blurred().count();
        if count == 0 {
            return Some(batch);
        }
        // Bound speculative transform evaluation and leave large jobs on
        // the ordinary path. The renderer itself bounds samples per shutter.
        if count > 2
            || job.settings.frame_count(comp) > 256
            || !(0.0..=720.0).contains(&comp.shutter_angle)
            || !(-360.0..=360.0).contains(&comp.shutter_phase)
        {
            return None;
        }
        let renderer = cx.renderer_on(JobRenderer::Cpu);
        for layer in blurred() {
            let mut classes = Vec::new();
            batch.draw.clear();
            for (&index, slot) in frames.iter().zip(&mut batch.slots) {
                if !ready() || cancelled(job.options.stop) {
                    return None;
                }
                let FrameSample::Progressive(t) = job.settings.sample(comp, index) else { return None };
                let matrices = if layer.is_active_at(t) {
                    let ctx = EvalCtx::new(&cx.project, job.comp, comp, t);
                    let placement = renderer.plain_solid_placement(&ctx, layer)?;
                    let mut bits = Vec::with_capacity(placement.matrices.len());
                    for matrix in placement.matrices {
                        if !matrix.0.iter().flatten().all(|x| x.is_finite()) {
                            return None;
                        }
                        bits.push(matrix.0.map(|row| row.map(f64::to_bits)));
                    }
                    Some(bits)
                } else {
                    None
                };
                let key = (*slot, matrices);
                *slot = match classes.iter().position(|old| *old == key) {
                    Some(i) => i,
                    None if classes.len() == limit => return None,
                    None => {
                        batch.draw.push(index);
                        classes.push(key);
                        classes.len() - 1
                    }
                };
            }
        }
        Some(batch)
    }
}
