//! Exact classes for a recurring generated movie, at its own raster scale.
//! Ordinary movie and splice proofs still decline all blurred layers.

use effectcraft_project::render_queue::FrameSample;
use effectcraft_render::EvalCtx;

use super::{BitDepth, ExactBatch, ExportPlan, MAX_LAYERS, MovieProof, cancelled, generated_settings};
use crate::{Cx, JobRenderer};

#[derive(PartialEq)]
enum Axis {
    Exact(u64),
    Taps(i64, u32),
}

#[derive(PartialEq)]
enum Pose {
    Matrix([[u64; 3]; 3]),
    Translation([Axis; 2]),
}

// For a unit translation the inverse maps each output pixel centre to
// (integer + 0.5 - shift). Bilinear sampling subtracts 0.5, takes the
// floor, then converts only the fractional weight to f32. Interpolating
// the same motion at different absolute times can change low f64 bits.
// Require identical taps and weights even after rounding the row origin,
// adding the column offset and subtracting the half pixel. Keep the exact
// matrix near integer and half-pixel boundaries (including clip edges).
fn taps(shift: f64, extent: u32) -> Axis {
    let error = 8.0 * f64::EPSILON * (shift.abs() + f64::from(extent) + 2.0);
    let base = (-shift).floor();
    let weight = -shift - base;
    if weight <= error || 1.0 - weight <= error || (weight - 0.5).abs() <= error {
        return Axis::Exact(shift.to_bits());
    }
    let low = (weight - error) as f32;
    let high = (weight + error) as f32;
    if low == high { Axis::Taps(base as i64, low.to_bits()) } else { Axis::Exact(shift.to_bits()) }
}

impl ExactBatch {
    /// First split on the complete center pose, without any native-grid
    /// visibility shortcut. Then compare every ordered shutter sample.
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
        let (w, h) = plan.coded_size();
        let mut batch = Self::classify(job, comp, plan, None, frames, MovieProof::CycleCenters, None)?;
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
        if count > 2 || job.settings.frame_count(comp) > 256 || !(0.0..=720.0).contains(&comp.shutter_angle) || !(-360.0..=360.0).contains(&comp.shutter_phase)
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
                    let mut poses = Vec::with_capacity(placement.matrices.len());
                    for matrix in placement.matrices {
                        if !matrix.0.iter().flatten().all(|x| x.is_finite()) {
                            return None;
                        }
                        let pose = if placement.sampling == effectcraft_raster::Sampling::Bilinear
                            && let [[1.0, 0.0, x], [0.0, 1.0, y], [0.0, 0.0, 1.0]] = matrix.0
                        {
                            Pose::Translation([taps(x, w), taps(y, h)])
                        } else {
                            Pose::Matrix(matrix.0.map(|row| row.map(f64::to_bits)))
                        };
                        poses.push(pose);
                    }
                    Some(poses)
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

#[test]
fn translating_a_large_coordinate_cannot_hide_a_changed_bilinear_weight() {
    // Rounding the whole translation to f32 would merge these distinct taps.
    let a = 2048.25_f64;
    let b = a + 0.00001;
    assert_eq!(a as f32, b as f32);
    assert!(taps(a, 4096) != taps(b, 4096));
    assert!(taps(a, 4096) == taps(a.next_up(), 4096));
    // Straddling a texel boundary can also change the source pixel.
    assert!(taps(2048.0_f64.next_down(), 4096) != taps(2048.0_f64.next_up(), 4096));
}
