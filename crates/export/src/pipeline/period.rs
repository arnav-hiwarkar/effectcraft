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

/// Shortest whole-GOP prefix, in frames, repeated exactly over the entire output span.
pub(crate) fn seed_frames(job: &Cx<'_>, comp: &Comp, total: u64, keyint: u32) -> Option<u64> {
    let running = || job.sound() && !job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed));
    let k = u64::from(keyint);
    let limit = MAX_SEED.min(total / 2);
    if k == 0 || k > limit || total > MAX_FRAMES || !total.is_multiple_of(k) || !running() {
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

    let mut periods = Vec::new();
    periods.try_reserve_exact((limit / k) as usize).ok()?;
    periods.extend((1..=limit / k).map(|n| n * k).filter(|&p| total.is_multiple_of(p)));

    // Intersect the surviving periods across layers in stack order. Keep just one layer's
    // prefix at a time. Even an inactive layer must match both activation and Position.
    let mut prefix = Vec::new();
    prefix.try_reserve_exact(limit as usize).ok()?;
    for layer in &comp.layers {
        let pos = layer.transform()?.get("position")?;
        prefix.clear();
        for i in 0..total {
            if !running() {
                return None;
            }
            let FrameSample::Progressive(t) = job.settings.sample(comp, i) else { return None };
            let ctx = EvalCtx::new(&job.project, job.job.comp, comp, t);
            let Value::Vec3(v) = ctx.value(layer, pos) else { return None };
            if !v.iter().all(|x| x.is_finite()) {
                return None;
            }
            let sample = (layer.is_active_at(t), v.map(f64::to_bits));
            periods.retain(|&p| i < p || prefix.get((i % p) as usize) == Some(&sample));
            if periods.is_empty() {
                return None;
            }
            if i < limit {
                prefix.push(sample);
            }
        }
    }
    running().then_some(*periods.first()?)
}
