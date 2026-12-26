//! The per-frame compositing walk on the GPU: the same steps as `Renderer::draw_comp` (layer
//! order, 3D runs, collapsed precomps, track mattes, Preserve Transparency, layer styles, motion
//! blur, bit-depth quantisation, colour conversions), with layer pixels taken from the CPU
//! renderer and its layer cache. Classic and Advanced 3D runs (environment skies included) and
//! adjustment layers run on the GPU; steps without a GPU implementation (anything a kernel
//! declines) read the canvas back, run on the CPU and upload the result.

use std::sync::Arc;

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerSource, MatteKind, Quality};
use effectcraft_raster::Image;
use effectcraft_render::{EvalCtx, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage};
use crate::ops;

/// Full output dimensions for the YUV encoder, which only accepts whole frames.
pub(crate) fn frame_size(r: &Renderer, comp_id: ItemId, t: Tick) -> Option<(u32, u32)> {
    let ctx = r.eval_ctx(comp_id, t)?;
    Some(effectcraft_render::frame_size(ctx.comp.width, ctx.comp.height, r.opts.scale))
}

/// Only shrink the destination canvas. Renderer::placement already subtracts the
/// ROI origin. Source effects, their sampling grids and layer cache keys stay intact.
/// Decline scenes that require a full canvas, destination coordinates or a 3D camera.
fn roi_size(r: &Renderer, ctx: &EvalCtx, full: (u32, u32)) -> Option<(u32, u32)> {
    let [x, y, w, h] = r.opts.roi?;
    if r.depth() != 0
        || ![x, y, w, h, r.opts.scale].into_iter().all(f64::is_finite)
        || r.opts.scale <= 0.0
        || x < 0.0
        || y < 0.0
        || x + w > f64::from(ctx.comp.width)
        || y + h > f64::from(ctx.comp.height)
        || ctx.comp.has_3d()
    {
        return None;
    }
    let (left, top, width, height) = r.roi_offset()?;
    // Independent rounding of origin and size can add a pixel at reduced scale.
    if left + f64::from(width) > f64::from(full.0) || top + f64::from(height) > f64::from(full.1) {
        return None;
    }
    for layer in r.visible_layers(ctx) {
        if !matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Solid { .. } | LayerSource::Text | LayerSource::Shape)
            || layer.switches.adjustment
            || (r.opts.motion_blur && ctx.comp.enable_motion_blur && layer.switches.motion_blur)
            || layer.blend_mode != BlendMode::Normal
            || layer.preserve_transparency
            || layer.track_matte.is_some()
            || r.quality(layer) == Quality::Wireframe
            || styles::active(ctx, layer)
        {
            return None;
        }
    }
    Some((width, height))
}

/// Render a comp frame into a GPU image (the canvas in the output space, as
/// `Renderer::comp_frame_cpu` returns it). `None` when something cannot run here (the caller
/// renders on the CPU instead).
pub(crate) fn render<'g>(e: &mut Enc<'g>, r: &Renderer, comp_id: ItemId, t: Tick) -> Option<GpuImage> {
    render_with_tail(e, r, comp_id, t, |_, _, _, _| false)
}

/// A movie sink may consume the last 2D draw itself. Offer it only after
/// damage reuse declines and when no colour transform follows that draw.
/// The sink is responsible for the final layer's bit-depth quantization.
/// The last argument tells it whether this is also the first draw on the
/// transparent root canvas. A nested or collapsed draw cannot claim this.
pub(crate) fn render_with_tail<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    comp_id: ItemId,
    t: Tick,
    mut defer: impl FnMut(&mut Enc, &EvalCtx<'a>, &'a Layer, bool) -> bool,
) -> Option<GpuImage> {
    if r.opts.roi.is_some() && (cfg!(target_arch = "wasm32") || e.g.deferred.is_some()) {
        return None;
    }
    let ctx = r.eval_ctx(comp_id, t)?;
    let full = effectcraft_render::frame_size(ctx.comp.width, ctx.comp.height, r.opts.scale);
    let (w, h) = if r.opts.roi.is_some() { roi_size(r, &ctx, full)? } else { full };
    if r.depth() > 16 || !e.g.fits(w, h) {
        return None;
    }
    let mut canvas = match crate::damage::draw(e, r, &ctx, (w, h)) {
        Some(result) => result?,
        None => {
            let mut canvas = e.zeros(w, h);
            let mut deferred = false;
            draw_layers(e, r, &ctx, &mut canvas, |e, layer, first| {
                deferred = r.depth() == 0
                    && r.pipe().from_blend().is_none()
                    && r.output_pipe().output().is_none()
                    && r.output_pipe().output_hdr().is_none()
                    && defer(e, &ctx, layer, first);
                deferred
            })?;
            if deferred {
                return Some(canvas);
            }
            canvas
        }
    };
    let pipe = r.pipe();
    if let Some(c) = pipe.from_blend() {
        canvas = ops::convert(e, &canvas, &c);
    }
    if let Some(l) = pipe.levels {
        canvas = ops::quantize(e, &canvas, l);
    }
    let out = r.output_pipe();
    if r.depth() == 0
        && let Some(c) = out.output()
    {
        canvas = ops::convert(e, &canvas, &c);
        if let Some(l) = pipe.levels {
            canvas = ops::quantize(e, &canvas, l);
        }
    }
    if r.depth() == 0
        && let Some((lin, mode, enc)) = out.output_hdr()
    {
        on_cpu(e, &mut canvas, |img| {
            effectcraft_render::color::output_hdr(img, lin, mode, enc);
            pipe.quantize(img);
        })?;
    }
    Some(canvas)
}

/// Run a CPU drawing step on the canvas (read back, draw, upload).
fn on_cpu(e: &mut Enc, canvas: &mut GpuImage, f: impl FnOnce(&mut Image)) -> Option<()> {
    let mut img = e.download(canvas)?;
    f(&mut img);
    *canvas = e.g.upload_image(&img)?;
    Some(())
}

fn draw_comp<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, canvas: &mut GpuImage) -> Option<()> {
    draw_layers(e, r, ctx, canvas, |_, _, _| false)
}

/// The first of the `visible` layers that is not hidden by one above it. Footage hides those below
/// only with its picture at hand, from which it is then drawn.
fn first_seen(r: &Renderer, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32)) -> usize {
    let solid = r.covered_below(ctx, visible, size);
    let above = &visible[solid..];
    // (with linear blending the layer is drawn from another picture than the one looked at here)
    let footage = if r.pipe().to_blend().is_some() { 0 } else { r.covered_by_footage(ctx, above, size, true) };
    let read = |l: &Layer| movie_levels(r, ctx, l).is_some() || picture(r, ctx, l).is_some_and(|p| !p.img.is_empty());
    let first = if footage > 0 && above.get(footage).is_some_and(|l| read(l)) { solid + footage } else { solid };
    r.read_hidden(ctx, &visible[..first]);
    first
}

fn draw_layers<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    ctx: &EvalCtx<'a>,
    canvas: &mut GpuImage,
    mut defer: impl FnMut(&mut Enc, &'a Layer, bool) -> bool,
) -> Option<()> {
    let visible = r.visible_layers(ctx);
    let levels = r.pipe().levels;
    let mut i = first_seen(r, ctx, &visible, (canvas.width, canvas.height));
    while i < visible.len() {
        // A device that ran out of memory (or was lost) on an earlier layer fails every later
        // one: give the frame back to the CPU now instead of drawing the rest of the comp.
        e.g.check_health().ok()?;
        if visible[i].is_3d() {
            let mut j = i;
            while j < visible.len() && visible[j].is_3d() {
                j += 1;
            }
            draw_3d(e, r, ctx, &visible[i..j], canvas)?;
            i = j;
        } else {
            match r.collapsed(ctx, visible[i]) {
                Some(collapsed) => draw_collapsed(e, r, ctx, visible[i], &collapsed, canvas)?,
                None if i + 1 == visible.len() && defer(e, visible[i], i == 0) => return Some(()),
                None => draw_layer(e, r, ctx, visible[i], canvas)?,
            }
            i += 1;
        }
        // 8/16 bpc: the comp is an integer buffer after every layer.
        if let Some(l) = levels {
            *canvas = ops::quantize(e, canvas, l);
        }
    }
    Some(())
}

/// A run of consecutive 3D layers: Classic 3D on the GPU (`classic3d`), with 3D adjustment
/// layers splitting the run as on the CPU; Advanced 3D, wireframes and runs the kernel cannot
/// hold draw on the CPU.
fn draw_3d<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, run: &[&'a Layer], canvas: &mut GpuImage) -> Option<()> {
    // Environment Light Background layers: the sky behind the rest of the run (drawn first, as
    // `three_d::compose::draw_run` does).
    if run.iter().any(|l| l.environment_background) {
        for l in run.iter().filter(|l| l.environment_background) {
            if let Some(sky) = r.sky_draw(ctx, l) {
                *canvas = crate::adv3d::sky(e, &sky, canvas)?;
            }
        }
        let rest: Vec<&'a Layer> = run.iter().copied().filter(|l| !l.environment_background).collect();
        return draw_3d(e, r, ctx, &rest, canvas);
    }
    if let Some(k) = run.iter().position(|l| l.switches.adjustment) {
        draw_3d(e, r, ctx, &run[..k], canvas)?;
        draw_layer(e, r, ctx, run[k], canvas)?;
        return draw_3d(e, r, ctx, &run[k + 1..], canvas);
    }
    if run.is_empty() {
        return Some(());
    }
    // Advanced 3D: rendered and composited on the GPU (`adv3d`).
    if let Some(prep) = r.prepare_adv_run(ctx, run, (canvas.width, canvas.height)) {
        match crate::adv3d::draw_run(e, &prep, canvas) {
            Some(img) => *canvas = img,
            None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    // Advanced 3D with layers on the 2D compositing path (blend modes, track mattes, Preserve
    // Transparency).
    if let Some(split) = r.split_adv_run(ctx, run, (canvas.width, canvas.height)) {
        match draw_split(e, r, ctx, &split, canvas) {
            Some(img) => *canvas = img,
            None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    match r.prepare_3d_run_windowed(ctx, run, (canvas.width, canvas.height)).and_then(|prep| crate::classic3d::draw_run(e, &prep, canvas)) {
        Some(img) => *canvas = img,
        None => on_cpu(e, canvas, |img| r.draw_3d_run(ctx, run, img))?,
    }
    Some(())
}

/// `three_d::adv::draw_run`'s split path on the GPU canvas: the plain layers as one scene over
/// the canvas, then each special layer (far to near) rendered alone, hidden where the main
/// scene is nearer, matted (a 3D matte through the camera, else the 2D placement), Preserve
/// Transparency and blended. `None` = render the run on the CPU.
fn draw_split(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, split: &effectcraft_render::three_d::adv::SplitRun, canvas: &GpuImage) -> Option<GpuImage> {
    let (w, h) = (canvas.width, canvas.height);
    let main_prep = split.main();
    if main_prep.out != (w, h) {
        return None;
    }
    let encode = !main_prep.linear;
    let main = crate::adv3d::resolve_run(e, &main_prep)?;
    let mut cv = match &main {
        Some(m) => crate::adv3d::finish(e, m, encode, Some(canvas)),
        None => canvas.clone(),
    };
    for i in 0..split.len() {
        let Some(iso) = crate::adv3d::resolve_run(e, &split.special(i))? else { continue };
        let iso = match &main {
            Some(m) => crate::adv3d::occluded(e, &iso, m, encode),
            None => crate::adv3d::finish(e, &iso, encode, None),
        };
        let matte3d = split.with_matte3d(i, |p| match p {
            None => Some(e.zeros(w, h)),
            Some(p) => Some(match crate::adv3d::resolve_run(e, p)? {
                Some(m) => crate::adv3d::finish(e, &m, encode, None),
                None => e.zeros(w, h),
            }),
        });
        let matte3d = match matte3d {
            Some(m) => Some(m?),
            None => None,
        };
        composite_iso_with(e, r, ctx, split.layer(i), iso, &mut cv, 1.0, matte3d, None)?;
    }
    Some(cv)
}

fn draw_collapsed<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    ctx: &EvalCtx<'a>,
    layer: &'a Layer,
    collapsed: &effectcraft_render::Collapsed,
    canvas: &mut GpuImage,
) -> Option<()> {
    let opacity = r.layer_opacity(ctx, layer);
    if opacity <= 0.0 {
        return Some(());
    }
    let matte = r.track_matte(ctx, layer).is_some();
    if layer.blend_mode == BlendMode::Normal && !matte && !layer.preserve_transparency {
        if let Some((sub, nctx)) = r.collapse_into(ctx, layer, collapsed, opacity) {
            draw_comp(e, &sub, &nctx, canvas)?;
        }
        return Some(());
    }
    let Some((sub, nctx)) = r.collapse_into(ctx, layer, collapsed, 1.0) else { return Some(()) };
    let mut iso = e.zeros(canvas.width, canvas.height);
    draw_comp(e, &sub, &nctx, &mut iso)?;
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
}

fn draw_layer(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    let out = draw_layer_on(e, r, ctx, layer, canvas);
    e.mem_gate();
    out
}

fn draw_layer_on(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    if layer.switches.adjustment {
        if draw_adjustment(e, r, ctx, layer, canvas).is_some() {
            return Some(());
        }
        return on_cpu(e, canvas, |img| r.draw_layer_cpu(ctx, layer, img));
    }
    if r.quality(layer) == Quality::Wireframe {
        // The layer's bounds as a one-pixel outline (the CPU's pixels).
        *canvas = crate::adv3d::wireframe(e, canvas, &r.wireframe_pixels(ctx, layer, (canvas.width, canvas.height)));
        return Some(());
    }
    let opacity = r.layer_opacity(ctx, layer);
    if opacity <= 0.0 || r.out_of_sight(ctx, layer, (canvas.width, canvas.height)) {
        return Some(());
    }
    if r.paired_effect_motion(ctx, layer) {
        let backdrop = canvas.clone();
        let mut accumulated = e.zeros(canvas.width, canvas.height);
        r.sample_paired_effect_motion(ctx, layer, |sample, at, weight| {
            let mut image = backdrop.clone();
            draw_layer(e, sample, at, layer, &mut image)?;
            accumulated = ops::warp(
                e,
                &accumulated,
                &image,
                &effectcraft_geom::Mat3::IDENTITY,
                ops::WarpOptions { sampling: effectcraft_raster::Sampling::Nearest, mode: BlendMode::Normal, opacity: 1.0, seed: 0 },
                Some(weight),
            );
            Some(())
        })?;
        *canvas = accumulated;
        return Some(());
    }
    if let Some(done) = draw_precomp(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    if let Some(done) = draw_resident_fx(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    if let Some(done) = draw_picture(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    let Some(st) = r.styled_layer(ctx, layer) else { return Some(()) };
    if st.plain {
        return composite_layer(e, r, ctx, layer, &st.body, canvas, opacity);
    }
    // Layer styles: exterior passes with their own modes and the body with the layer's mode,
    // the outside of a Stroke combined beside the body where they share a pixel; the layer's
    // opacity fades the whole stack; knockout, channel switches and motion blur sub-samples
    // (a Dissolve body averaged first, then dissolved once) as on the CPU.
    let bl = styles::blending(ctx, layer);
    let (w, h) = (canvas.width, canvas.height);
    let pl = r.styled_placement(ctx, layer, &st);
    let mut passes = Vec::with_capacity(st.passes.len());
    for ((b, m), at) in st.passes.iter().zip(pl.passes) {
        passes.push((Placed::upload(e, b, at)?, *m));
    }
    let mut body = Placed::upload(e, &st.body, pl.body)?;
    let track = r.track_matte(ctx, layer);
    if track.is_some() || layer.preserve_transparency {
        // Isolation starts on transparent black. No exterior pass reads
        // the real backdrop until the entire stack has been averaged.
        let [x, y, width, height] = plan_stack((w, h), pl.samples, &mut passes, &mut body).unwrap_or([0, 0, w, h]);
        // A changing crop must not pin one transparent texture per size.
        let clear = if (width, height) == (w, h) { e.zeros(w, h) } else { e.image(width, height) };
        let iso = average_samples(e, &clear, pl.samples, Some(&clear), |e, i, img| {
            warp_stack(e, img, &passes, &body, i, BlendMode::Normal, Some((&clear, [x, y])))
        });
        let (iso, origin) = if let Some((m, kind)) = track {
            let (mask, offset) = placed_matte(e, r, ctx, m, (w, h))?;
            ops::matte_at(e, (&iso, [x, y]), (&mask, offset), kind)
        } else {
            (iso, [x, y])
        };
        let blend = (layer.blend_mode, layer.preserve_transparency);
        *canvas = ops::blend_at(e, canvas, (&iso, origin), blend, opacity, layer.id.0 as u32, r.pipe().levels);
        return Some(());
    }
    let content = if bl.knockout > 0 { Some(Placed::upload(e, &st.content, pl.content)?) } else { None };
    let knock = |e: &mut Enc, i: usize, mut img: GpuImage| {
        if let Some(c) = &content {
            let clear = e.zeros(w, h);
            let k = c.warp(e, clear, i, BlendMode::Normal);
            img = ops::knockout(e, &img, &k);
        }
        img
    };
    let tmp = if matches!(layer.blend_mode, BlendMode::Dissolve | BlendMode::DancingDissolve) {
        let below = average_samples(e, canvas, pl.samples, None, |e, i, img| {
            let img = knock(e, i, img);
            warp_passes(e, img, &passes, i)
        });
        let clear = e.zeros(w, h);
        let averaged = average_samples(e, &clear, pl.samples, Some(&clear), |e, i, img| body.warp(e, img, i, BlendMode::Normal));
        ops::blend_full(e, &below, &averaged, layer.blend_mode, 1.0, body.at.seed, None)
    } else {
        average_samples(e, canvas, pl.samples, None, |e, i, img| {
            let img = knock(e, i, img);
            warp_stack(e, img, &passes, &body, i, layer.blend_mode, None)
        })
    };
    *canvas = ops::channel_mix(e, canvas, &tmp, bl.channels, opacity);
    Some(())
}

/// A plain layer with effects, its effect stack run on the GPU: the source (+ masks, from the
/// layer cache) uploads once while unchanged, the effects stay resident and the result is
/// placed directly; the CPU path instead runs each GPU-capable effect run through an
/// upload → kernels → readback, then uploads the result again to place it. `None`: not this
/// kind of layer (draw it the usual way); `Some(None)`: the GPU failed.
fn draw_resident_fx(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if !layer.switches.effects
        || layer.effects().is_none_or(|f| f.children.is_empty())
        || styles::active(ctx, layer)
        // Unchanged since the last frame: the cached result uploads once (the usual path).
        || r.layer_is_static(ctx, layer)
    {
        return None;
    }
    // Keep animated effects on the device through isolation, matte / Preserve Transparency
    // and blend. Leave CPU stacks, profiling and unavailable accelerators on the old path.
    let isolated = layer.preserve_transparency || r.track_matte(ctx, layer).is_some();
    if isolated {
        if r.profile.is_some() {
            return None;
        }
        let accel = r.active_accel()?;
        let mut enabled = layer.effects()?.groups().filter(|g| g.enabled).peekable();
        enabled.peek()?;
        for group in enabled {
            let effectcraft_project::GroupKind::Effect { effect } = &group.kind else { return None };
            let spec = effectcraft_effects::find(effect)?;
            if !spec.gpu || !accel.supports_effect(spec.id) {
                return None;
            }
        }
    }
    // Share the footage picture with all layers that use the same frame and colour conversion.
    // For other inputs use the cached layer buffer.
    let (src, offset, scale) = if let Some((src, scale)) = byte_picture(e, r, ctx, layer) {
        let origin = ctx.effect_bounds(layer).1;
        (src, origin.map(|v| v * scale), scale)
    } else if let Some(p) = picture(r, ctx, layer) {
        if p.img.is_empty() {
            return Some(Some(()));
        }
        let Some(src) = e.g.upload_picture(&p.img, p.conversion) else { return Some(None) };
        (src, p.effect_offset, p.scale)
    } else {
        let input = r.layer_input(ctx, layer, 0)?;
        if input.img.is_empty() {
            return Some(Some(()));
        }
        let Some(src) = e.g.upload_buf(&input) else { return Some(None) };
        (src, input.offset, input.scale)
    };
    let pipe = r.pipe();
    // `layer_input` is in effect space: run the stack there, then back to layer space.
    let mut fx = crate::effects::GpuFx::new(e, src, offset, scale, pipe.levels);
    if isolated {
        fx.require_resident();
    }
    let origin = r.run_layer_effects_on(ctx, layer, &mut fx);
    let Some((mut img, mut offset, scale)) = fx.finish() else {
        return if isolated && e.g.check_health().is_ok() { None } else { Some(None) };
    };
    offset = [offset[0] - origin[0] * scale, offset[1] - origin[1] * scale];
    if img.width == 0 || img.height == 0 {
        return Some(Some(()));
    }
    if let Some(c) = pipe.to_blend() {
        img = ops::convert(e, &img, &c);
    }
    // The placement only reads the buffer's size, offset and scale.
    let shape = Buf { img: Image { width: img.width, height: img.height, data: Vec::new() }, offset, scale };
    #[cfg(test)]
    if isolated {
        ISOLATED_DRAWS.with(|count| count.set(count.get() + 1));
    }
    Some(composite_src(e, r, ctx, layer, &shape, img, canvas, opacity))
}

#[cfg(test)]
thread_local! {
    pub(crate) static ISOLATED_DRAWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Shared footage pictures ([`picture`]); tests turn it off to compare.
pub(crate) static SHARED_PICTURES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Native movie levels are already in working space at the project depth.
/// Placement and effect origins belong to the layer, never to the shared texture.
pub(crate) fn movie_levels(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<(Arc<effectcraft_render::disk_cache::Frame8>, f64)> {
    if !SHARED_PICTURES.load(std::sync::atomic::Ordering::Relaxed) || r.profile.is_some() {
        return None;
    }
    r.movie_levels(ctx, layer)
}

fn byte_picture(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<(GpuImage, f64)> {
    let (frame, scale) = movie_levels(r, ctx, layer)?;
    Some((e.upload_levels(&frame)?, scale))
}

/// The layer's source as a shareable footage picture (`Renderer::footage_picture`), unless
/// sharing is off or per-layer timings are being recorded (those time the layer-cache path).
pub(crate) fn picture(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<effectcraft_render::FootagePicture> {
    if !SHARED_PICTURES.load(std::sync::atomic::Ordering::Relaxed) || r.profile.is_some() {
        return None;
    }
    r.footage_picture(ctx, layer)
}

/// A plain footage layer with a shareable picture (`Renderer::footage_picture`) and no
/// conversion to the blending space. Place it using the texture shared by all layers with
/// the same input frame and working-space conversion. `None` lets other paths handle the
/// layer. `Some(None)` reports a GPU failure.
fn draw_picture(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if (layer.switches.effects && layer.effects().is_some_and(|f| !f.children.is_empty())) || styles::active(ctx, layer) || r.pipe().to_blend().is_some() {
        return None;
    }
    let (src, scale) = if let Some(input) = byte_picture(e, r, ctx, layer) {
        input
    } else {
        let p = picture(r, ctx, layer)?;
        if p.img.is_empty() {
            return Some(Some(()));
        }
        let Some(src) = e.g.upload_picture(&p.img, p.conversion) else { return Some(None) };
        (src, p.scale)
    };
    // The placement only reads the buffer's size, offset and scale.
    let shape = Buf { img: Image { width: src.width, height: src.height, data: Vec::new() }, offset: [0.0; 2], scale };
    Some(composite_src(e, r, ctx, layer, &shape, src, canvas, opacity))
}

/// [`composite_layer`] of a GPU image `src` shaped like `shape`.
#[allow(clippy::too_many_arguments)]
fn composite_src(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, shape: &Buf, src: GpuImage, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    if opacity <= 0.0 {
        return Some(());
    }
    let at = r.placement(ctx, layer, shape);
    let levels = r.pipe().levels;
    let track = r.track_matte(ctx, layer);
    if track.is_none() && !layer.preserve_transparency {
        *canvas = place_uploaded(e, canvas, &src, &at, layer.blend_mode, opacity, levels);
        return Some(());
    }
    // A small body stays local even for a dense, distant or absent mask.
    // Plan before acquiring the mask so dense bodies can release their
    // input first. Evaluate a stateful placement only once on either path.
    if let Some(body) = ops::Isolation::new((canvas.width, canvas.height), &src, &at, 1.0) {
        let (iso, origin) = isolated_window(e, r, ctx, canvas, body, track)?;
        let blend = (layer.blend_mode, layer.preserve_transparency);
        *canvas = ops::blend_at(e, canvas, (&iso, origin), blend, opacity, layer.id.0 as u32, levels);
        return Some(());
    }
    let clear = e.zeros(canvas.width, canvas.height);
    let iso = place_uploaded(e, &clear, &src, &at, BlendMode::Normal, 1.0, None);
    drop(src);
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
}

/// A cropped body and optional 2D matte, shared by layers and adjustment
/// coverage. The returned origin belongs to the product, not either input.
fn isolated_window(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    canvas: &GpuImage,
    body: ops::Isolation<'_>,
    track: Option<(&Layer, MatteKind)>,
) -> Option<(GpuImage, [u32; 2])> {
    let Some((m, kind)) = track else { return Some(body.local(e)) };
    let size = (canvas.width, canvas.height);
    let Some(mask) = MatteSource::prepare(e, r, ctx, m)? else {
        // Missing coverage is black before inversion. Keep the multiply
        // for zero-alpha colour and nonfinite values.
        let (img, origin) = body.local(e);
        let black = e.zeros(1, 1);
        return Some(ops::matte_at(e, (&img, origin), (&black, origin), kind));
    };
    if let Some(crop) = mask.crop(size) {
        return Some(body.masked(e, canvas, crop, kind));
    }
    let (img, origin) = body.local(e);
    let full = mask.full(e, size);
    Some(ops::matte_at(e, (&img, origin), (&full, [0, 0]), kind))
}

/// A 2D precomp layer, its nested comp rendered resident on the GPU (`walk::render` one level
/// down) instead of by the CPU compositor and uploaded every frame (`Renderer::layer_source`
/// renders nested comps on the CPU: depth > 0). Then the layer's effects (resident), its
/// placement, track matte / Preserve Transparency and blend, as for any layer. `None`: not this
/// kind of layer, or the nested comp needs the CPU path (masks, layer styles, proxies,
/// overrides, frame blending, nested motion-blur sampling; see `Renderer::precomp_source`);
/// `Some(None)`: the GPU failed.
fn draw_precomp(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32) -> Option<Option<()>> {
    if layer.masks().is_some_and(|m| !m.children.is_empty()) || styles::active(ctx, layer) {
        return None;
    }
    let (sub, item, lt, bs) = r.precomp_source(ctx, layer)?;
    // A nested comp the GPU can't take (nested too deep, over the texture limit, content it
    // declines) goes back to the CPU path for this layer only; only a device failure fails the
    // frame.
    let Some(mut src) = render(e, &sub, item, lt) else {
        return if e.g.check_health().is_ok() { None } else { Some(None) };
    };
    let pipe = r.pipe();
    // `masked_source` quantises a non-solid source to the project's depth.
    if let Some(l) = pipe.levels {
        src = ops::quantize(e, &src, l);
    }
    let (mut img, offset, scale) = if layer.switches.effects && layer.effects().is_some_and(|f| !f.children.is_empty()) {
        // Effects run in effect space (0.7.0): from the layer bounds' corner.
        let o = ctx.effect_bounds(layer).1;
        let mut fx = crate::effects::GpuFx::new(e, src, [o[0] * bs, o[1] * bs], bs, pipe.levels);
        r.run_layer_effects_on(ctx, layer, &mut fx);
        let Some((img, off, sc)) = fx.finish() else { return Some(None) };
        (img, [off[0] - o[0] * sc, off[1] - o[1] * sc], sc)
    } else {
        (src, [0.0; 2], bs)
    };
    if img.width == 0 || img.height == 0 {
        return Some(Some(()));
    }
    if let Some(c) = pipe.to_blend() {
        img = ops::convert(e, &img, &c);
    }
    let shape = Buf { img: Image { width: img.width, height: img.height, data: Vec::new() }, offset, scale };
    Some(composite_src(e, r, ctx, layer, &shape, img, canvas, opacity))
}

/// Adjustment layer (`Renderer::draw_adjustment`): the effect stack runs on the comp below,
/// resident on the GPU (non-GPU effects read back, run on the CPU and upload), and the result
/// replaces the canvas inside the layer's footprint × track matte × opacity, or blends onto it in
/// the layer's blend mode when that isn't Normal. `None` = draw it on the CPU.
fn draw_adjustment(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage) -> Option<()> {
    let opacity = r.layer_opacity(ctx, layer);
    let Some(foot) = r.adjustment_footprint(ctx, layer) else { return Some(()) };
    let (w, h) = (canvas.width, canvas.height);
    let (matte, origin) = adjustment_matte(e, r, ctx, layer, &foot, canvas)?;
    let pipe = r.pipe();
    // Effects run in the working space, not the linear blending space.
    let below = match pipe.from_blend() {
        Some(c) => ops::convert(e, canvas, &c),
        None => canvas.clone(),
    };
    let mut fx = crate::effects::GpuFx::new(e, below, [0.0; 2], r.opts.scale, pipe.levels);
    r.run_effects_on(ctx, layer, true, &mut fx);
    let (mut adjusted, offset, _) = fx.finish()?;
    // An effect that changed the frame (Motion Tile's Output size): back onto the canvas.
    if let Some((dx, dy)) = effectcraft_effects::adjustment_crop(offset, [0.0; 2], (adjusted.width, adjusted.height), (w, h)) {
        adjusted = e.crop(&adjusted, dx, dy, w, h);
    }
    if adjusted.width != w || adjusted.height != h {
        return Some(());
    }
    if let Some(c) = pipe.to_blend() {
        adjusted = ops::convert(e, &adjusted, &c);
    }
    *canvas = if layer.blend_mode == BlendMode::Normal {
        ops::adjust_mix(e, canvas, &adjusted, (&matte, origin), opacity)
    } else {
        // The adjusted comp is a layer in that mode over the comp below (#2618).
        let (iso, _) = ops::matte_at(e, (&adjusted, [0, 0]), (&matte, origin), MatteKind::Alpha);
        ops::blend_full(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, None)
    };
    Some(())
}

fn composite_layer(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, buf: &Arc<Buf>, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    if !buf.img.is_empty() {
        let src = e.g.upload_buf(buf)?;
        return composite_src(e, r, ctx, layer, buf, src, canvas, opacity);
    }
    // Even an empty isolated body must reach a stencil blend.
    if r.track_matte(ctx, layer).is_some() || layer.preserve_transparency {
        let clear = e.zeros(canvas.width, canvas.height);
        return composite_iso(e, r, ctx, layer, clear, canvas, opacity);
    }
    Some(())
}

/// Track matte / Preserve Transparency on an isolated layer render, then blend.
fn composite_iso(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, iso: GpuImage, canvas: &mut GpuImage, opacity: f32) -> Option<()> {
    composite_iso_with(e, r, ctx, layer, iso, canvas, opacity, None, r.pipe().levels)
}

/// `Renderer::composite_iso_with`: the matte from `matte_img` when given (a 3D matte drawn
/// through the camera), else the matte layer placed in 2D; the blend quantised to `levels`.
#[allow(clippy::too_many_arguments)]
fn composite_iso_with(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    iso: GpuImage,
    canvas: &mut GpuImage,
    opacity: f32,
    matte_img: Option<GpuImage>,
    levels: Option<f32>,
) -> Option<()> {
    let iso = track_matte(e, r, ctx, layer, iso, matte_img)?;
    let blend = (layer.blend_mode, layer.preserve_transparency);
    *canvas = ops::blend_at(e, canvas, (&iso, [0, 0]), blend, opacity, layer.id.0 as u32, levels);
    Some(())
}

/// The same input and placement feed the cropped and full 2D matte paths.
struct MatteSource {
    src: GpuImage,
    at: effectcraft_render::Placement,
    opacity: f32,
}

impl MatteSource {
    /// Some(None) is transparent black. Only an upload failure aborts the frame.
    fn prepare(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, m: &Layer) -> Option<Option<Self>> {
        if !m.is_active_at(ctx.time) {
            return Some(None);
        }
        let Some(buf) = r.layer_buf(ctx, m) else { return Some(None) };
        let opacity = ctx.opacity(m) as f32;
        if buf.img.is_empty() || opacity <= 0.0 {
            return Some(None);
        }
        Some(Some(Self { src: e.g.upload_buf(&buf)?, at: r.placement(ctx, m, &buf), opacity }))
    }

    fn crop(&self, size: (u32, u32)) -> Option<ops::Isolation<'_>> {
        ops::Isolation::new(size, &self.src, &self.at, self.opacity)
    }

    fn full(&self, e: &mut Enc, size: (u32, u32)) -> GpuImage {
        let clear = e.zeros(size.0, size.1);
        place_uploaded(e, &clear, &self.src, &self.at, BlendMode::Normal, self.opacity, None)
    }
}

/// `Renderer::apply_track_matte`: `img` (comp-sized) times the layer's track matte, if it has
/// one; `matte_img` as in [`composite_iso_with`].
fn track_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, img: GpuImage, matte_img: Option<GpuImage>) -> Option<GpuImage> {
    let Some((m, kind)) = r.track_matte(ctx, layer) else { return Some(img) };
    if let Some(mask) = matte_img.filter(|i| (i.width, i.height) == (img.width, img.height)) {
        return Some(ops::matte(e, &img, &mask, kind));
    }
    // The output remains canvas-sized. A styled, 3D or adjustment body
    // can still use a small 2D matte without expanding the matte itself.
    let (mask, origin) = placed_matte(e, r, ctx, m, (img.width, img.height))?;
    Some(ops::matte_at(e, (&img, [0, 0]), (&mask, origin), kind).0)
}

/// Return the placement and its canvas origin. The movie packer reads
/// directly from this texture, including when its final draw is deferred.
pub(crate) fn placed_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, m: &Layer, size: (u32, u32)) -> Option<(GpuImage, [u32; 2])> {
    let Some(mask) = MatteSource::prepare(e, r, ctx, m)? else { return Some((e.zeros(1, 1), [0, 0])) };
    Some(match mask.crop(size) {
        Some(crop) => crop.local(e),
        None => (mask.full(e, size), [0, 0]),
    })
}

#[cfg(test)]
mod styled_tests;

/// A styled layer's buffer on the GPU (none when empty) and where it lands.
struct Placed {
    src: Option<GpuImage>,
    at: effectcraft_render::Placement,
    // Empty for ordinary full-canvas warps. Once admitted, one entry per
    // shutter position, retaining misses so later samples stay in phase.
    local: Vec<Option<ops::WarpPlan>>,
}

impl Placed {
    fn upload(e: &mut Enc, buf: &Arc<Buf>, at: effectcraft_render::Placement) -> Option<Self> {
        let src = if buf.img.is_empty() { None } else { Some(e.g.upload_buf(buf)?) };
        Some(Self { src, at, local: Vec::new() })
    }

    fn warp(&self, e: &mut Enc, target: GpuImage, sample: usize, mode: BlendMode) -> GpuImage {
        let miss = |e: &Enc, target: GpuImage| {
            // A missed stencil covers nothing, so nothing below it shows.
            if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) { e.zeros(target.width, target.height) } else { target }
        };
        let Some(src) = &self.src else { return miss(e, target) };
        if let Some(plan) = self.local.get(sample) {
            return match plan {
                Some(plan) => plan.draw(e, &target, src, &mut Vec::new()),
                None => miss(e, target),
            };
        }
        let opts = ops::WarpOptions { sampling: self.at.sampling, mode, opacity: 1.0, seed: self.at.seed };
        ops::warp_q(e, &target, src, &self.at.matrices[sample], opts, None, None)
    }
}

/// Plan the entire isolated stack before recording any commands. Retain
/// the original full-canvas inverse and the exact clipped warp bounds.
/// A decline leaves every pass on the original full-canvas path.
fn plan_stack(size: (u32, u32), samples: usize, passes: &mut [(Placed, styles::PassBlend)], body: &mut Placed) -> Option<[u32; 4]> {
    if !(1..=64).contains(&samples) {
        return None;
    }
    let mut support = ops::Support::new(size)?;
    let mut prepare = |part: &Placed, mode| {
        let mut plans = Vec::new();
        let Some(src) = &part.src else { return Some(plans) };
        if part.at.matrices.len() != samples {
            return None;
        }
        plans.try_reserve_exact(samples).ok()?;
        for m in &part.at.matrices {
            if !m.0.iter().flatten().all(|v| v.is_finite()) {
                return None;
            }
            let opts = ops::WarpOptions { sampling: part.at.sampling, mode, opacity: 1.0, seed: part.at.seed };
            let plan = ops::warp_plan(size, (src.width, src.height), m, opts, None, None);
            if let Some(warp) = &plan {
                support.include(warp)?;
            }
            plans.push(plan);
        }
        Some(plans)
    };
    let body_plans = prepare(body, BlendMode::Normal)?;
    let mut exterior = Vec::new();
    exterior.try_reserve_exact(passes.len()).ok()?;
    for (pass, blend) in passes.iter() {
        // The ring is placed in Normal mode. Its own mode is applied by
        // blend_beside after sampling, independently of the body.
        let mode = match blend.coverage {
            styles::PassCoverage::Own => blend.mode,
            styles::PassCoverage::BodyGap => BlendMode::Normal,
        };
        exterior.push(prepare(pass, mode)?);
    }
    let [x, y, w, h] = support.window()?;
    let install = |part: &mut Placed, mut plans: Vec<Option<ops::WarpPlan>>| {
        for warp in plans.iter_mut().flatten() {
            warp.params.u[1][..2].copy_from_slice(&[x, y]);
        }
        part.local = plans;
    };
    install(body, body_plans);
    for ((pass, _), plans) in passes.iter_mut().zip(exterior) {
        install(pass, plans);
    }
    log::trace!(target: "effectcraft_gpu", "styled isolation {w}x{h} at ({x},{y}) on {size:?}, {samples} samples");
    Some([x, y, w, h])
}

/// The exterior passes, bottom first, each composited in its own mode (the outside of a
/// Stroke included, for a Dissolve body drawn over them afterwards).
fn warp_passes(e: &mut Enc, mut img: GpuImage, passes: &[(Placed, styles::PassBlend)], sample: usize) -> GpuImage {
    for (pass, blend) in passes {
        img = pass.warp(e, img, sample, blend.mode);
    }
    img
}

/// One sub-sample of the stack, as the CPU's `warp_stack`: the `Own` passes in their modes,
/// then the body in `body_mode`, combined beside the outside of a Stroke where they share a
/// pixel (each share placed on transparency, then `ops::blend_beside` over the backdrop).
fn warp_stack(
    e: &mut Enc,
    mut img: GpuImage,
    passes: &[(Placed, styles::PassBlend)],
    body: &Placed,
    sample: usize,
    body_mode: BlendMode,
    isolated: Option<(&GpuImage, [u32; 2])>,
) -> GpuImage {
    let mut beside = None;
    let mut clear_backdrop = isolated.is_some();
    for (pass, blend) in passes {
        match blend.coverage {
            styles::PassCoverage::Own => {
                img = pass.warp(e, img, sample, blend.mode);
                clear_backdrop = false;
            }
            styles::PassCoverage::BodyGap => beside = Some((pass, blend.mode)),
        }
    }
    match beside {
        Some((pass, mode)) => {
            let (clear, origin) = match isolated {
                Some((clear, origin)) => (clear.clone(), origin),
                None => (e.zeros(img.width, img.height), [0, 0]),
            };
            let placed_body = body.warp(e, clear.clone(), sample, BlendMode::Normal);
            let placed_ring = pass.warp(e, clear, sample, BlendMode::Normal);
            let backdrop = (!clear_backdrop).then_some(&img);
            ops::blend_beside(e, backdrop, &placed_body, &placed_ring, (body_mode, mode), body.at.seed, origin)
        }
        None => body.warp(e, img, sample, body_mode),
    }
}

/// The stack `draw` composites over `backdrop`, averaged over `samples` motion-blur sub-samples
/// as the CPU's `composite_styled` does.
fn average_samples(
    e: &mut Enc,
    backdrop: &GpuImage,
    samples: usize,
    clear: Option<&GpuImage>,
    draw: impl Fn(&mut Enc, usize, GpuImage) -> GpuImage,
) -> GpuImage {
    if samples <= 1 {
        return draw(e, 0, backdrop.clone());
    }
    let mut acc = clear.cloned().unwrap_or_else(|| e.zeros(backdrop.width, backdrop.height));
    let k = 1.0 / samples as f32;
    for i in 0..samples {
        let sample = draw(e, i, backdrop.clone());
        let opts = ops::WarpOptions { sampling: effectcraft_raster::Sampling::Nearest, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        acc = ops::warp(e, &acc, &sample, &effectcraft_geom::Mat3::IDENTITY, opts, Some(k));
    }
    acc
}

/// Only the coverage is local. Neighbourhood effects must still see the
/// entire backdrop, even when only a few adjusted pixels will be visible.
fn adjustment_matte(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    buf: &Arc<Buf>,
    canvas: &GpuImage,
) -> Option<(GpuImage, [u32; 2])> {
    let size = (canvas.width, canvas.height);
    let image = if buf.img.is_empty() {
        e.zeros(size.0, size.1)
    } else {
        let src = e.g.upload_buf(buf)?;
        let at = r.placement(ctx, layer, buf);
        if let Some(body) = ops::Isolation::new(size, &src, &at, 1.0) {
            return isolated_window(e, r, ctx, canvas, body, r.track_matte(ctx, layer));
        }
        let clear = e.zeros(size.0, size.1);
        place_uploaded(e, &clear, &src, &at, BlendMode::Normal, 1.0, None)
    };
    Some((track_matte(e, r, ctx, layer, image, None)?, [0, 0]))
}

pub(crate) fn place_uploaded(
    e: &mut Enc,
    target: &GpuImage,
    src: &GpuImage,
    pl: &effectcraft_render::Placement,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> GpuImage {
    if let [m] = pl.matrices.as_slice() {
        return ops::warp_q(e, target, src, m, ops::WarpOptions { sampling: pl.sampling, mode, opacity, seed: pl.seed }, None, levels);
    }
    if let Some(blended) = ops::blend_shutter(e, target, src, pl, mode, opacity, levels) {
        return blended;
    }
    let acc = e.zeros(target.width, target.height);
    let acc = ops::accumulate_warps(e, acc, src, &pl.matrices, pl.sampling);
    ops::blend_full(e, target, &acc, mode, opacity, pl.seed, levels)
}
