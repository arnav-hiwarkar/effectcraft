//! Replacement audio visualizers need the solid's coordinate system, but
//! only need its pixels when the audio layer is missing.

use super::{Buf, EffectCtx, EffectEnv, EffectStack, EvalCtx, FxHost, GroupKind, Layer, LayerSource, Renderer, styles};
use effectcraft_effects::MarksPlan;

impl Renderer<'_> {
    pub(super) fn solid_marks(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Buf> {
        if !layer.switches.effects || !matches!(layer.source, LayerSource::Solid { .. }) {
            return None;
        }
        let mut enabled = layer.effects()?.groups().enumerate().filter(|(_, g)| g.enabled);
        let (index, g) = enabled.next()?;
        let GroupKind::Effect { effect } = &g.kind else { return None };
        if !matches!(effect.as_str(), "ec.generate.audiospectrum" | "ec.generate.audiowaveform")
            || layer.switches.adjustment
            || layer.is_3d()
            || self.part.is_some()
            || self.active_accel().is_some()
            || self.mb_on(ctx, layer)
            || layer.masks().is_some_and(|m| !m.children.is_empty())
            || styles::active(ctx, layer)
            || g.any_prop(&mut |p| p.has_expression())
        {
            return None;
        }
        let grid = self.solid_grid(layer)?;
        let (layer_size, origin) = ctx.effect_bounds(layer);
        if grid.scale != 1.0 || origin != [0.0; 2] || layer_size != [f64::from(grid.width), f64::from(grid.height)] {
            return None;
        }
        // Only one optional Glow. Keep padding unclamped on both grids,
        // and vertical box radii small enough for 32-row sum restarts.
        let glow = if let Some((_, tail)) = enabled.next() {
            if enabled.next().is_some()
                || !matches!(&tail.kind, GroupKind::Effect { effect } if effect == "ec.stylize.glow")
                || tail.any_prop(&mut |p| p.has_expression())
                || grid.width.max(grid.height) > 8192
            {
                return None;
            }
            let params = self.effect_params(ctx, layer, tail);
            if !(0.0..=20.0).contains(&params.f("radius"))
                || !(0.0..=255.0).contains(&params.f("intensity"))
                || params.e("glowOperation") != 1
            {
                return None;
            }
            true
        } else {
            false
        };
        let params = self.effect_params(ctx, layer, g);
        if params.b("compositeOnOriginal") {
            return None;
        }
        let host = FxHost { r: self, ctx, layer, origin, index, original: None, aux: &Default::default() };
        let env = EffectEnv { host: Some(&host), comp_time: ctx.time.seconds(), effect_index: index, ..Default::default() };
        let fx = EffectCtx { params: &params, time: layer.layer_time(ctx.time).seconds(), layer_size, seed: g.uid as u32, adjustment: false, env };
        let mut buf = MarksPlan::on_solid(effect, &fx, [grid.width, grid.height], grid.pixel, glow);
        self.pipe.quantize(&mut buf.img);
        if glow {
            let stack = EffectStack { first: index + 1, adjustment: false, window: None, limit: usize::MAX, origin };
            buf = self.effect_space_stack(ctx, layer, buf, stack, None);
        }
        Some(buf)
    }
}
