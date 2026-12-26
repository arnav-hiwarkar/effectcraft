//! Allocate a nested CPU canvas at its eventual trimmed size. A compact
//! source can be requested for any Echo sample, including a remapped time.

use super::{BlendMode, Buf, Comp, FrameBlend, ItemId, LayerSource, Quality, Renderer, Tick, blend_frames, vec2};
use effectcraft_geom::Mat3;

impl<'a> Renderer<'a> {
    /// Called on the nested renderer, after proxy, time and instance resolution.
    /// Frame Mix is pointwise. Its inputs must share the union of their actual
    /// extents, including any layer which is active at just one endpoint.
    pub(super) fn sparse_nested(&self, item: ItemId, first: Tick, mix: Option<(Tick, f32)>) -> Option<Buf> {
        if self.depth == 0
            || self.depth > 16
            || self.opts.scale != 1.0
            || self.clip.is_some()
            || self.profile.is_some()
            || self.active_accel().is_some()
            || self.pipe.linear_blend
        {
            return None;
        }
        let comp = self.project.comp(item)?;
        if comp.layers.len() > 16 || comp.width == 0 || comp.height == 0 {
            return None;
        }
        let mut bounds = [comp.width, comp.height, 0, 0];
        self.include_solids(item, comp, first, &mut bounds)?;
        if let Some((second, weight)) = mix {
            if !(0.0..1.0).contains(&weight) {
                return None;
            }
            self.include_solids(item, comp, second, &mut bounds)?;
        }
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            bounds = [0; 4];
        }
        let [x, y, end_x, end_y] = Buf::trim_window((comp.width, comp.height), bounds)?;
        let offset = [-f64::from(x), -f64::from(y)];
        // Only the destination origin changes. Keep the comp, layer coordinates,
        // per-layer rounding and cache inputs of the regular nested draw.
        let shifted = Renderer { outer: Some(Mat3::translate(vec2(offset[0], offset[1]))), ..*self };
        let draw = |time| shifted.drawn(item, comp, time, (end_x - x, end_y - y)).finish();
        let a = draw(first);
        let img = match mix {
            Some((second, w)) => blend_frames(FrameBlend::FrameMix, &a, &draw(second), w),
            None => a,
        };
        Some(Buf { img, offset, scale: 1.0 })
    }

    /// Prove exact support before allocating either frame. No expression may
    /// run twice during the proof and the draw. Reject subpixel sampling,
    /// effects, masks and shutter sweeps rather than estimating their reach.
    fn include_solids(&self, item: ItemId, comp: &'a Comp, time: Tick, bounds: &mut [u32; 4]) -> Option<()> {
        let ctx = self.ctx(item, comp, time);
        for layer in self.visible_layers(&ctx) {
            if !matches!(layer.source, LayerSource::Solid { .. })
                || !self.independent_2d(&ctx, layer)
                || layer.switches.adjustment
                || layer.switches.motion_blur
                || layer.switches.collapse
                || self.quality(layer) != Quality::Best
                || layer.blend_mode != BlendMode::Normal
                || layer.track_matte.is_some()
                || layer.preserve_transparency
                || layer.layer_styles().is_some()
                || layer.masks().is_some_and(|m| !m.children.is_empty())
                || layer.effects().is_some_and(|fx| !fx.children.is_empty())
                || layer.props.any_prop(&mut |p| p.has_expression())
                || ctx.opacity(layer) != 1.0
            {
                return None;
            }
            let grid = self.solid_grid(layer)?;
            let [[a, b, x], [c, d, y], _] = ctx.layer_to_comp(layer).0.0;
            if grid.scale != 1.0 || [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] || x.fract() != 0.0 || y.fract() != 0.0 {
                return None;
            }
            let x0 = (x as u32).min(comp.width);
            let y0 = (y as u32).min(comp.height);
            let x1 = ((x + f64::from(grid.width)) as u32).min(comp.width);
            let y1 = ((y + f64::from(grid.height)) as u32).min(comp.height);
            if x0 < x1 && y0 < y1 {
                bounds[0] = bounds[0].min(x0);
                bounds[1] = bounds[1].min(y0);
                bounds[2] = bounds[2].max(x1);
                bounds[3] = bounds[3].max(y1);
            }
        }
        Some(())
    }
}
