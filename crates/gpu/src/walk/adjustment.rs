//! Small adjustment layers use the renderer's exact coverage. The backdrop,
//! including the halo read by the effect stack, stays resident on the device.
use effectcraft_render::color::PxRect;

use super::{BlendMode, Enc, EvalCtx, GpuImage, Image, Layer, Renderer, ops};

pub(super) fn effects(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    canvas: &GpuImage,
    offset: [f64; 2],
) -> Option<(GpuImage, [f64; 2], f64)> {
    let pipe = r.pipe();
    let below = match pipe.from_blend() {
        Some(c) => ops::convert(e, canvas, &c),
        None => canvas.clone(),
    };
    let mut fx = crate::effects::GpuFx::new(e, below, offset, r.opts.scale, pipe.levels);
    r.run_effects_on(ctx, layer, true, &mut fx);
    fx.finish()
}

pub(super) fn mix(e: &mut Enc, r: &Renderer, layer: &Layer, canvas: &GpuImage, mut adjusted: GpuImage, matte: &GpuImage, opacity: f32) -> GpuImage {
    if let Some(c) = r.pipe().to_blend() {
        adjusted = ops::convert(e, &adjusted, &c);
    }
    if layer.blend_mode == BlendMode::Normal {
        ops::adjust_mix(e, canvas, &adjusted, matte, opacity)
    } else {
        // The adjusted comp is a layer in that mode over the comp below (#2618).
        let iso = ops::matte(e, &adjusted, matte, effectcraft_project::MatteKind::Alpha);
        ops::blend_full(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, None)
    }
}

pub(super) fn draw(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    canvas: &mut GpuImage,
    opacity: f32,
    (mask, covered, input): (Image, PxRect, PxRect),
) -> Option<()> {
    if mask.is_empty() {
        return Some(());
    }
    let (w, h) = (mask.width, mask.height);
    let (iw, ih) = (input.x1 - input.x0, input.y1 - input.y0);
    let offset = [-f64::from(input.x0), -f64::from(input.y0)];
    let matte = e.g.upload_image(&mask)?;
    drop(mask);
    let below = e.crop(canvas, input.x0.into(), input.y0.into(), iw, ih);
    let (mut adjusted, result_offset, scale) = effects(e, r, ctx, layer, &below, offset)?;
    // A future effect changing its coordinate system invalidates the proof.
    // Return to the CPU with the original canvas untouched.
    if result_offset != offset || scale != r.opts.scale || (adjusted.width, adjusted.height) != (iw, ih) {
        return None;
    }
    let body = if input == covered {
        below
    } else {
        let (x, y) = (i64::from(covered.x0 - input.x0), i64::from(covered.y0 - input.y0));
        adjusted = e.crop(&adjusted, x, y, w, h);
        e.crop(&below, x, y, w, h)
    };
    let mut patch = mix(e, r, layer, &body, adjusted, &matte, opacity);
    // The canvas may be shared with a cache or an earlier shutter sample.
    // Only tag the result rounded when both the old and new pixels are.
    let mut out = e.scratch(canvas.width, canvas.height);
    if let Some(levels) = r.pipe().levels.filter(|&levels| canvas.levels == Some(levels)) {
        patch = ops::quantize(e, &patch, levels);
        out.levels = Some(levels);
    }
    e.copy_into(canvas, &out, 0, 0);
    e.copy_into(&patch, &out, covered.x0, covered.y0);
    log::trace!(target: "effectcraft_gpu", "adjustment CPU coverage {covered:?}, GPU input {input:?} on {}x{}", canvas.width, canvas.height);
    *canvas = out;
    Some(())
}

#[cfg(test)]
mod tests;
