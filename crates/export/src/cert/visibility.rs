//! Canonicalize positions before refining sample equivalence classes.
//! All layers have already passed the exact batch dependency checks.

use super::{Comp, EvalCtx, Job, PxRect, Source, Tick, cancelled};

/// One bit per layer, bottom first. Only a contiguous stack of plain opaque
/// solids starting at the bottom participates. This keeps arbitrary artwork
/// out of the backdrop and allows an independent title above the stack.
/// A miss keeps the original pose key for that sample.
pub(super) fn hidden_positions(job: &Job<'_>, comp: &Comp, times: &[Tick]) -> Option<Vec<u64>> {
    let mut hidden = vec![0; times.len()];
    if times.len() < 2 || comp.layers.len() < 2 {
        return Some(hidden);
    }
    let sources: Vec<_> = comp
        .layers
        .iter()
        .rev()
        .map_while(|layer| {
            if !layer.effects()?.children.is_empty() {
                return None;
            }
            let position = layer.transform()?.get("position")?;
            Some((Source::solid(job, layer, false)?, position.is_animated()))
        })
        .collect();
    // The topmost source cannot be hidden by the rest.
    if !sources.iter().rev().skip(1).any(|(_, animated)| *animated) {
        return Some(hidden);
    }
    let canvas = PxRect { x0: 0, y0: 0, x1: comp.width, y1: comp.height };
    let mut rects = vec![canvas; sources.len()];
    let mut moving = Vec::new();
    let first = EvalCtx::new(job.project, job.comp, comp, times[0]);
    for (i, (source, animated)) in sources.iter().enumerate() {
        if *animated || !times.iter().all(|&t| source.layer.is_active_at(t)) {
            moving.push((i, source));
        } else {
            let Some(r) = source.opaque_rect(&first, canvas) else { return Some(hidden) };
            rects[i] = r;
        }
    }
    'sample: for (&time, mask) in times.iter().zip(&mut hidden) {
        if cancelled(job.options.stop) {
            return None;
        }
        let ctx = EvalCtx::new(job.project, job.comp, comp, time);
        for &(i, source) in &moving {
            let Some(r) = source.opaque_rect(&ctx, canvas) else { continue 'sample };
            rects[i] = r;
        }
        // Every non-writer is covered by higher last writers. Their poses
        // stay in the class key, so a reveal or a moved cover splits it.
        let writers = effectcraft_render::opaque_writers(&rects)?;
        *mask = ((1u64 << rects.len()) - 1) & !writers;
    }
    Some(hidden)
}
