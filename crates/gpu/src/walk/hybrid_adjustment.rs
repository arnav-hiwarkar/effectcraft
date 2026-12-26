//! Small adjustment layers use the renderer's exact coverage. The backdrop,
//! including the halo read by the effect stack, stays resident on the device.
use effectcraft_render::color::PxRect;

use super::{BlendMode, Enc, EvalCtx, GpuImage, Image, Layer, Renderer, ops};

fn effects(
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

/// Consume the mask in row order. Output i overwrites a channel of pixel
/// floor(i / 4), whose alpha has already been read. No second host plane.
fn upload_alpha(e: &Enc, mut mask: Image) -> Option<wgpu::Buffer> {
    let count = mask.data.len();
    let limits = e.g.device.limits();
    let bytes = count.checked_mul(4)?.max(16);
    if !e.g.fits(mask.width, mask.height)
        || count != (mask.width as usize).checked_mul(mask.height as usize)?
        || bytes > limits.max_storage_buffer_binding_size as usize
        || bytes as u64 > limits.max_buffer_size
        || !e.g.has_kernel("adjust_alpha")
    {
        return None;
    }
    let values = mask.data.as_flattened_mut();
    for i in 0..count {
        values[i] = values[i * 4 + 3];
    }
    // Enc::data pads sub-four-float buffers to the minimum binding size.
    let data = e.data(&values[..count]);
    e.g.transfers.count(true, bytes);
    Some(data)
}

fn mix(
    e: &mut Enc,
    (canvas, covered): (&GpuImage, PxRect),
    (adjusted, inset): (&GpuImage, [u32; 2]),
    alpha: &wgpu::Buffer,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> GpuImage {
    let mut p = crate::context::Params::default();
    p.u[0][0] = ops::mode_id(mode);
    p.u[1] = [covered.x0, covered.y0, inset[0], inset[1]];
    p.f[0] = [opacity, levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0];
    let mut patch = e.scratch(covered.x1 - covered.x0, covered.y1 - covered.y0);
    e.pixels("adjust_alpha", &p, canvas, Some(adjusted), &patch, Some(alpha));
    patch.levels = levels;
    patch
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
    // The resident GPU Alpha matte clamps before Screen, but the CPU
    // adjustment multiplies by raw coverage. Let the CPU own overshoot.
    if layer.blend_mode == BlendMode::Screen && mask.data.iter().any(|p| !(0.0..=1.0).contains(&p[3])) {
        log::trace!(target: "effectcraft_gpu", "Screen coverage outside [0,1], using CPU adjustment");
        return None;
    }
    let (w, h) = (mask.width, mask.height);
    let (iw, ih) = (input.x1 - input.x0, input.y1 - input.y0);
    let offset = [-f64::from(input.x0), -f64::from(input.y0)];
    let alpha = upload_alpha(e, mask)?;
    let below = e.crop(canvas, input.x0.into(), input.y0.into(), iw, ih);
    let (mut adjusted, result_offset, scale) = effects(e, r, ctx, layer, &below, offset)?;
    // A future effect changing its coordinate system invalidates the proof.
    // Return to the CPU with the original canvas untouched.
    if result_offset != offset || scale != r.opts.scale || (adjusted.width, adjusted.height) != (iw, ih) {
        return None;
    }
    // Read the canvas directly. With no return conversion the patch
    // shader can also read the effect result at its halo inset.
    let mut inset = [covered.x0 - input.x0, covered.y0 - input.y0];
    if let Some(c) = r.pipe().to_blend() {
        if input != covered {
            adjusted = e.crop(&adjusted, inset[0].into(), inset[1].into(), w, h);
            inset = [0, 0];
        }
        adjusted = ops::convert(e, &adjusted, &c);
    }
    // Only claim a rounded canvas when the exterior already has this depth.
    let levels = r.pipe().levels.filter(|&levels| canvas.levels == Some(levels));
    let patch = mix(e, (canvas, covered), (&adjusted, inset), &alpha, layer.blend_mode, opacity, levels);
    e.patch_canvas(canvas, &patch, covered.x0, covered.y0);
    log::trace!(target: "effectcraft_gpu", "adjustment CPU coverage {covered:?}, GPU input {input:?} on {}x{}", canvas.width, canvas.height);
    Some(())
}

#[cfg(test)]
mod tests;
