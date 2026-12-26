//! Coverage for a bounded adjustment on a device-resident backdrop.
//! Placement and matte sampling use the very same raster path as draw_adjustment.
use effectcraft_project::GroupKind;

use super::{BlendMode, Coverage, EvalCtx, Image, Layer, LayerSource, Mat3, MatteKind, Renderer, SourceWindow, cache, color::PxRect, covers_canvas};

impl Renderer<'_> {
    /// The trimmed coverage image, its absolute rectangle, and the rectangle
    /// of backdrop pixels needed by the GPU effect stack. An empty image means
    /// that no pixel is covered. A refusal names the reason for keeping the
    /// whole canvas, for the compositor's trace.
    pub fn adjustment_window(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Result<(Image, PxRect, PxRect), &'static str> {
        let independent = |l: &Layer| {
            matches!(l.source, LayerSource::Solid { .. }) && self.independent_2d(ctx, l) && !l.props.any_prop(&mut |p| p.has_expression())
        };
        if !layer.switches.adjustment
            || !matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
            || self.depth != 0
            || self.clip.is_some()
            || self.opts.roi.is_some()
            || self.part.is_some()
            || !independent(layer)
            || !self.opts.scale.is_finite()
            || self.opts.scale <= 0.0
        {
            return Err("requires independent 2D Normal or Screen adjustment on the root canvas");
        }
        // A provider with its own effects could trigger another device pass
        // while preparing the coverage. Leave those on the existing route.
        if let Some((m, _)) = self.track_matte(ctx, layer)
            && (!independent(m) || m.switches.adjustment || (m.switches.effects && m.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled))))
        {
            return Err("track matte requires ordinary placement");
        }
        let reach = self.device_adjustment_reach(ctx, layer).ok_or("unproved effect support")?;
        if reach >= size.0.max(size.1) {
            return Err("effect support spans the canvas");
        }
        let matte = self.device_coverage(ctx, layer, size)?;
        let covered = matte.rect();
        let input = PxRect {
            x0: covered.x0.saturating_sub(reach),
            y0: covered.y0.saturating_sub(reach),
            x1: covered.x1.saturating_add(reach).min(size.0),
            y1: covered.y1.saturating_add(reach).min(size.1),
        };
        // The hybrid path uploads a fresh RGBA32F mask. Keep that transfer
        // under 8 MiB and leave large sweeps on resident device placement.
        let pixels = u64::from(input.x1 - input.x0) * u64::from(input.y1 - input.y0);
        if pixels > u64::from(size.0) * u64::from(size.1) / 2 || matte.image.data.len() > 512 * 1024 {
            return Err("input exceeds half the canvas or coverage upload exceeds 8 MiB");
        }
        Ok((matte.image, covered, input))
    }

    fn device_coverage(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Result<Coverage, &'static str> {
        // As in make_adjustment_matte, the unmasked solid is constant white.
        // Prove this before requesting its (potentially UHD) footprint. A
        // positive matte contributes zero everywhere outside its own landing.
        if let Some((m, kind)) = self.track_matte(ctx, layer)
            && layer.masks().is_none_or(|masks| masks.children.is_empty())
            && !self.blurred(ctx, layer)
            && let Some(grid) = self.solid_grid(layer)
        {
            let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
            let matrix = self.window_matrix(ctx, layer, window);
            if matrix.0[2] == [0.0, 0.0, 1.0] && covers_canvas(&matrix, window.size, size) {
                if !matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
                    return Err("inverted matte has an opaque exterior");
                }
                if !m.is_active_at(ctx.time) {
                    return Ok(Coverage::placed(Image::new(0, 0), 0, 0));
                }
                let grid = self.solid_grid(m).ok_or("unknown provider grid")?;
                if u64::from(grid.width) * u64::from(grid.height) > 512 * 1024 {
                    return Err("large provider source");
                }
                let buf = self.layer_buf(ctx, m).ok_or("missing matte source")?;
                let opacity = ctx.opacity(m) as f32;
                let at = self.placement(ctx, m, &buf);
                let landing = self.isolated_crop(size, &at, &buf, opacity, None).ok_or("unbounded or large matte")?;
                return Ok(Coverage::on_white(landing, kind, size));
            }
        }
        let foot = self.adjustment_footprint(ctx, layer).ok_or("missing adjustment footprint")?;
        let placement = self.placement(ctx, layer, &foot);
        // The normal isolation limit rejects a comp-sized source even if
        // its masks leave a tiny footprint. At identity the source alpha
        // bounds are already canvas coordinates. Keep the ordinary warp
        // so sampling, clamping and blending remain the CPU's.
        let crop = if (foot.img.width, foot.img.height) == size
            && placement.matrices.as_slice() == [Mat3::IDENTITY]
            && layer.track_matte.is_none()
            && layer.masks().is_some_and(|m| m.groups().any(|g| g.enabled))
        {
            let [x0, y0, x1, y1] = Coverage::support(&foot.img).unwrap_or_default();
            self.isolated_crop(size, &placement, &foot, 1.0, Some(PxRect { x0, y0, x1, y1 }))
        } else {
            self.isolated_crop(size, &placement, &foot, 1.0, None)
        }
        .ok_or("unbounded or large placement")?;
        let (image, x, y) = match self.track_matte(ctx, layer) {
            Some(track) => self.mask_crop(ctx, track, crop, size),
            None => crop,
        };
        Ok(Coverage::placed(image, x, y).trimmed())
    }

    /// The GPU uses the same sampled Gaussian and three box radii as
    /// the rasterizer. Only accept their shared two-axis case. In particular
    /// a fractional Fast Box needs a CPU interpolation between two radii.
    fn device_adjustment_reach(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u32> {
        let Some(fx) = layer.effects().filter(|_| layer.switches.effects) else { return Some(0) };
        let scale = self.opts.scale;
        fx.groups().filter(|g| g.enabled).try_fold(0u32, |sum, g| {
            let GroupKind::Effect { effect } = &g.kind else { return None };
            if cache::pointwise_effect(effect) {
                return Some(sum);
            }
            let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
            if params.e("dimensions") != 0 {
                return None;
            }
            match effect.as_str() {
                "ec.blur.gaussian" if (params.f("blurriness") * scale).is_finite() => {}
                "ec.blur.fastbox" if (params.f("radius") * scale).fract() == 0.0 && params.f("iterations").is_finite() => {}
                _ => return None,
            }
            sum.checked_add(effectcraft_effects::blur_reach(effect, &params, scale)?)
        })
    }
}
