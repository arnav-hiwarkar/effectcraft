//! The per-frame compositing walk on the GPU: the same steps as `Renderer::draw_comp` (layer
//! order, 3D runs, collapsed precomps, track mattes, Preserve Transparency, layer styles, motion
//! blur, bit-depth quantisation, colour conversions), with layer pixels taken from the CPU
//! renderer and its layer cache. Classic and Advanced 3D runs (environment skies included) and
//! adjustment layers run on the GPU; steps without a GPU implementation (anything a kernel
//! declines) read the canvas back, run on the CPU and upload the result.

use std::sync::Arc;

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerSource, Quality};
use effectcraft_raster::Image;
use effectcraft_render::{EvalCtx, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage};
use crate::ops::{self, Window};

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
    render_with_tail(e, r, comp_id, t, |_, _, _, _, _| false)
}

/// A movie sink may consume the last 2D draw itself when it lies above the
/// reusable prefix and no colour transform follows that draw.
/// The sink is responsible for the final layer's bit-depth quantization.
/// Pass the actual first-draw status and any picture already read to prove
/// that lower layers are hidden. Only the root starts on a blank canvas.
pub(crate) fn render_with_tail<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    comp_id: ItemId,
    t: Tick,
    mut defer: impl FnMut(&mut Enc, &EvalCtx<'a>, &'a Layer, bool, Option<&Cover>) -> bool,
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
    let visible = r.visible_layers(&ctx);
    // Resolve hidden reads first. A cached prefix is a real backdrop even
    // when the next layer is the first one the walk draws this frame.
    let (first, cover) = first_seen(r, &ctx, &visible, (w, h));
    let (start, mut canvas, clear) = match crate::damage::draw(e, r, &ctx, (w, h), &visible[first..]) {
        Some((count, result)) => ((first + count, None), result?, false),
        None => ((first, cover), e.zeros(w, h), true),
    };
    let mut deferred = false;
    draw_layers(e, r, &ctx, &mut canvas, &visible, start, |e, layer, first_draw, picture| {
        deferred = r.depth() == 0
            && r.pipe().from_blend().is_none()
            && r.output_pipe().output().is_none()
            && r.output_pipe().output_hdr().is_none()
            && defer(e, &ctx, layer, clear && first_draw, picture);
        deferred
    })?;
    if deferred {
        return Some(canvas);
    }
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
    let visible = r.visible_layers(ctx);
    let start = first_seen(r, ctx, &visible, (canvas.width, canvas.height));
    draw_layers(e, r, ctx, canvas, &visible, start, |_, _, _, _| false)
}

/// Keep the proof picture alive through placement. Asking the source again
/// could produce a different picture or fail after lower layers were skipped.
#[derive(Clone)]
pub(crate) enum Cover {
    Levels(Arc<effectcraft_render::disk_cache::Frame8>, f64),
    Picture(effectcraft_render::FootagePicture),
}

impl Cover {
    pub(crate) fn read(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Self> {
        if let Some((frame, scale)) = movie_levels(r, ctx, layer) {
            return Some(Self::Levels(frame, scale));
        }
        picture(r, ctx, layer).map(Self::Picture)
    }

    fn nonempty(&self) -> bool {
        match self {
            Self::Levels(frame, _) => frame.width != 0 && frame.height != 0,
            Self::Picture(p) => !p.img.is_empty(),
        }
    }
}

/// The first of the `visible` layers that is not hidden by one above it. Footage hides those below
/// only with its picture at hand, from which it is then drawn.
fn first_seen(r: &Renderer, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32)) -> (usize, Option<Cover>) {
    let solid = r.covered_below(ctx, visible, size);
    let above = &visible[solid..];
    // (with linear blending the layer is drawn from another picture than the one looked at here)
    let footage = if r.pipe().to_blend().is_some() { 0 } else { r.covered_by_footage(ctx, above, size, true) };
    let cover = if footage > 0 { above.get(footage).and_then(|l| Cover::read(r, ctx, l)).filter(Cover::nonempty) } else { None };
    let first = if cover.is_some() { solid + footage } else { solid };
    r.read_hidden(ctx, &visible[..first]);
    (first, cover)
}

fn draw_layers<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    ctx: &EvalCtx<'a>,
    canvas: &mut GpuImage,
    visible: &[&'a Layer],
    (first, mut cover): (usize, Option<Cover>),
    mut defer: impl FnMut(&mut Enc, &'a Layer, bool, Option<&Cover>) -> bool,
) -> Option<()> {
    let levels = r.pipe().levels;
    let mut i = first;
    while i < visible.len() {
        let verified = cover.take();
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
                None if i + 1 == visible.len() && defer(e, visible[i], i == first, verified.as_ref()) => return Some(()),
                None => draw_layer(e, r, ctx, visible[i], canvas, verified.as_ref())?,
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
        draw_layer(e, r, ctx, run[k], canvas, None)?;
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
        let matte = matte3d.filter(|img| (img.width, img.height) == (cv.width, cv.height)).map(Window::full);
        composite_iso_with(e, r, ctx, split.layer(i), Window::full(iso), &mut cv, 1.0, matte, None)?;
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

fn draw_layer(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, cover: Option<&Cover>) -> Option<()> {
    let out = draw_layer_on(e, r, ctx, layer, canvas, cover);
    e.mem_gate();
    out
}

fn draw_layer_on(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, cover: Option<&Cover>) -> Option<()> {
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
            draw_layer(e, sample, at, layer, &mut image, None)?;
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
    if cover.is_none() && let Some(done) = draw_resident_fx(e, r, ctx, layer, canvas, opacity) {
        return done;
    }
    if let Some(done) = draw_picture(e, r, ctx, layer, canvas, opacity, cover) {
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
    let body = Placed::upload(e, &st.body, pl.body)?;
    if r.track_matte(ctx, layer).is_some() || layer.preserve_transparency {
        let clear = e.zeros(w, h);
        let iso = average_samples(e, &clear, pl.samples, |e, i, img| warp_stack(e, img, &passes, &body, i, BlendMode::Normal));
        return composite_iso(e, r, ctx, layer, iso, canvas, opacity);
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
        let below = average_samples(e, canvas, pl.samples, |e, i, img| {
            let img = knock(e, i, img);
            warp_passes(e, img, &passes, i)
        });
        let clear = e.zeros(w, h);
        let averaged = average_samples(e, &clear, pl.samples, |e, i, img| body.warp(e, img, i, BlendMode::Normal));
        ops::blend_full(e, &below, &averaged, layer.blend_mode, 1.0, body.at.seed, None)
    } else {
        average_samples(e, canvas, pl.samples, |e, i, img| {
            let img = knock(e, i, img);
            warp_stack(e, img, &passes, &body, i, layer.blend_mode)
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
fn draw_picture(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, canvas: &mut GpuImage, opacity: f32, cover: Option<&Cover>) -> Option<Option<()>> {
    // The coverage proof already excludes enabled effects and styles.
    if cover.is_none()
        && ((layer.switches.effects && layer.effects().is_some_and(|f| !f.children.is_empty())) || styles::active(ctx, layer) || r.pipe().to_blend().is_some())
    {
        return None;
    }
    let (src, scale) = if let Some(verified) = cover {
        let uploaded = match verified {
            Cover::Levels(frame, scale) => e.upload_levels(frame).map(|src| (src, *scale)),
            Cover::Picture(p) => e.g.upload_picture(&p.img, p.conversion).map(|src| (src, p.scale)),
        };
        let Some(input) = uploaded else { return Some(None) };
        input
    } else if let Some(input) = byte_picture(e, r, ctx, layer) {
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
        if at.matrices.len() > 1 {
            let sum = ops::shutter_sum(e, canvas, &src, &at);
            ops::blend_window(e, canvas, &sum, layer.blend_mode, opacity, at.seed, levels);
        } else {
            *canvas = place_uploaded(e, canvas, &src, &at, layer.blend_mode, opacity, levels);
        }
        return Some(());
    }
    // Plan the body first. Dense bodies keep the original evaluation order
    // and need no second source resident while they are being placed.
    if !layer.preserve_transparency
        && let Some((m, kind)) = track
        && m.is_active_at(ctx.time)
        && let Some(body) = ops::Isolation::new(canvas, &src, &at, 1.0)
    {
        // Once evaluated, reuse the same matte on every fallback, including
        // a missing or empty source. None here means a transparent matte.
        let prepared = if let Some(buf) = r.layer_buf(ctx, m) {
            let mo = ctx.opacity(m) as f32;
            if buf.img.is_empty() || mo <= 0.0 {
                None
            } else {
                let mask = e.g.upload_buf(&buf)?;
                let pos = r.placement(ctx, m, &buf);
                if let Some(track) = ops::Isolation::new(canvas, &mask, &pos, mo)
                    && let Some(window) = body.matted(e, canvas, track, kind)
                {
                    ops::blend_window(e, canvas, &window, layer.blend_mode, opacity, at.seed, levels);
                    return Some(());
                }
                Some((mask, pos, mo))
            }
        } else {
            None
        };
        // A shared warp window would expand an expensive shutter or one
        // input is dense. Keep independent origins until multiplication.
        let size = (canvas.width, canvas.height);
        let iso = isolate(e, size, &src, &at, 1.0);
        drop(src);
        let mask = match prepared {
            Some((mask, pos, mo)) => isolate(e, size, &mask, &pos, mo),
            None => Window { img: e.zeros(1, 1), origin: iso.origin },
        };
        return composite_iso_with(e, r, ctx, layer, iso, canvas, opacity, Some(mask), levels);
    }
    let iso = isolate(e, (canvas.width, canvas.height), &src, &at, 1.0);
    drop(src);
    composite_iso_with(e, r, ctx, layer, iso, canvas, opacity, None, levels)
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
    let size = (canvas.width, canvas.height);
    let footprint = isolated_buf(e, r, ctx, layer, &foot, (size, [0, 0]), 1.0)?;
    let matte = track_matte(e, r, ctx, layer, footprint, None, size)?;
    // Use the CPU's pointwise proof. A blur or unknown GPU kernel can
    // depend on pixels outside the footprint or on the full image size.
    let small = u64::from(matte.img.width) * u64::from(matte.img.height) * 2 < u64::from(size.0) * u64::from(size.1);
    let (mut below, origin) = if small && !layer.is_3d() && effectcraft_render::cache::pointwise(layer) {
        let [x, y] = matte.origin;
        log::trace!(target: "effectcraft_gpu", "pointwise adjustment {}x{} at {x},{y} on {size:?}", matte.img.width, matte.img.height);
        (e.crop(canvas, i64::from(x), i64::from(y), matte.img.width, matte.img.height), matte.origin)
    } else {
        log::trace!(target: "effectcraft_gpu", "declined adjustment effect crop (large, 3D or nonlocal), using full {size:?}");
        (canvas.clone(), [0, 0])
    };
    let (w, h) = (below.width, below.height);
    let base = origin.map(|v| -f64::from(v));
    let pipe = r.pipe();
    // Effects run in the working space, not the linear blending space.
    if let Some(c) = pipe.from_blend() {
        below = ops::convert(e, &below, &c);
    }
    let mut fx = crate::effects::GpuFx::new(e, below, base, r.opts.scale, pipe.levels);
    r.run_effects_on(ctx, layer, true, &mut fx);
    let (mut adjusted, offset, _) = fx.finish()?;
    // An effect that changed the frame (Motion Tile's Output size): back onto the canvas.
    if let Some((dx, dy)) = effectcraft_effects::adjustment_crop(offset, base, (adjusted.width, adjusted.height), (w, h)) {
        adjusted = e.crop(&adjusted, dx, dy, w, h);
    }
    if adjusted.width != w || adjusted.height != h {
        log::trace!(target: "effectcraft_gpu", "adjustment geometry mismatch, declining GPU layer");
        return None;
    }
    if let Some(c) = pipe.to_blend() {
        adjusted = ops::convert(e, &adjusted, &c);
    }
    let adjusted = Window { img: adjusted, origin };
    if layer.blend_mode == BlendMode::Normal {
        // A 3D run is quantised once after its last layer.
        let levels = if layer.is_3d() { None } else { pipe.levels };
        ops::adjust_mix(e, canvas, &adjusted, &matte, opacity, levels);
    } else {
        // The adjusted comp is a layer in that mode over the comp below (#2618).
        let iso = ops::matte_windows(e, &adjusted, &matte, effectcraft_project::MatteKind::Alpha);
        ops::blend_window(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, None);
    }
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
    composite_iso_with(e, r, ctx, layer, Window::full(iso), canvas, opacity, None, r.pipe().levels)
}

/// `Renderer::composite_iso_with`: the matte from `matte_img` when given (a 3D matte drawn
/// through the camera), else the matte layer placed in 2D; the blend quantised to `levels`.
#[allow(clippy::too_many_arguments)]
fn composite_iso_with(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    iso: Window,
    canvas: &mut GpuImage,
    opacity: f32,
    matte_img: Option<Window>,
    levels: Option<f32>,
) -> Option<()> {
    let mut iso = track_matte(e, r, ctx, layer, iso, matte_img, (canvas.width, canvas.height))?;
    if layer.preserve_transparency {
        iso = Window::full(ops::preserve(e, &iso, canvas));
    }
    ops::blend_window(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, levels);
    Some(())
}

/// Keep the original placement for the dense fallback. A second evaluation
/// could change a stateful expression and move the matte.
pub(crate) fn isolate(e: &mut Enc, size: (u32, u32), src: &GpuImage, pl: &effectcraft_render::Placement, opacity: f32) -> Window {
    if let Some(window) = ops::isolate(e, size, src, pl, opacity) {
        return window;
    }
    log::trace!(target: "effectcraft_gpu", "declined isolated crop, using full placement on {size:?}");
    let clear = e.zeros(size.0, size.1);
    Window::full(place_uploaded(e, &clear, src, pl, BlendMode::Normal, opacity, None))
}

fn isolated_buf(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    buf: &Arc<Buf>,
    (size, empty_origin): ((u32, u32), [u32; 2]),
    opacity: f32,
) -> Option<Window> {
    if buf.img.is_empty() || opacity <= 0.0 {
        return Some(Window { img: e.zeros(1, 1), origin: empty_origin });
    }
    let src = e.g.upload_buf(buf)?;
    Some(isolate(e, size, &src, &r.placement(ctx, layer, buf), opacity))
}

/// The two textures have independent origins. A camera-rendered matte
/// already spans the canvas and must never be re-placed as a 2D layer.
fn track_matte(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    img: Window,
    matte_img: Option<Window>,
    size: (u32, u32),
) -> Option<Window> {
    let Some((m, kind)) = r.track_matte(ctx, layer) else { return Some(img) };
    let matte = match matte_img {
        Some(img) => img,
        None => placed_matte(e, r, ctx, m, size, img.origin)?,
    };
    Some(ops::matte_windows(e, &img, &matte, kind))
}

/// Both the layer walk and the movie packer use this same placement.
/// An absent matte is transparent everywhere. Anchor its one texel at
/// the body origin so that it cannot enlarge the union.
pub(crate) fn placed_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, m: &Layer, size: (u32, u32), empty_origin: [u32; 2]) -> Option<Window> {
    if m.is_active_at(ctx.time)
        && let Some(mb) = r.layer_buf(ctx, m)
    {
        return isolated_buf(e, r, ctx, m, &mb, (size, empty_origin), ctx.opacity(m) as f32);
    }
    Some(Window { img: e.zeros(1, 1), origin: empty_origin })
}

/// A styled layer's buffer on the GPU (none when empty) and where it lands.
struct Placed {
    src: Option<GpuImage>,
    at: effectcraft_render::Placement,
}

impl Placed {
    fn upload(e: &mut Enc, buf: &Arc<Buf>, at: effectcraft_render::Placement) -> Option<Self> {
        let src = if buf.img.is_empty() { None } else { Some(e.g.upload_buf(buf)?) };
        Some(Self { src, at })
    }

    fn warp(&self, e: &mut Enc, target: GpuImage, sample: usize, mode: BlendMode) -> GpuImage {
        let Some(src) = &self.src else {
            // An empty stencil covers nothing, so nothing below it shows through.
            return if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) { e.zeros(target.width, target.height) } else { target };
        };
        let opts = ops::WarpOptions { sampling: self.at.sampling, mode, opacity: 1.0, seed: self.at.seed };
        ops::warp_q(e, &target, src, &self.at.matrices[sample], opts, None, None)
    }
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
fn warp_stack(e: &mut Enc, mut img: GpuImage, passes: &[(Placed, styles::PassBlend)], body: &Placed, sample: usize, body_mode: BlendMode) -> GpuImage {
    let mut beside = None;
    for (pass, blend) in passes {
        match blend.coverage {
            styles::PassCoverage::Own => img = pass.warp(e, img, sample, blend.mode),
            styles::PassCoverage::BodyGap => beside = Some((pass, blend.mode)),
        }
    }
    match beside {
        Some((pass, mode)) => {
            let (w, h) = (img.width, img.height);
            let placed_body = body.warp(e, e.zeros(w, h), sample, BlendMode::Normal);
            let placed_ring = pass.warp(e, e.zeros(w, h), sample, BlendMode::Normal);
            ops::blend_beside(e, &img, &placed_body, &placed_ring, body_mode, mode, body.at.seed)
        }
        None => body.warp(e, img, sample, body_mode),
    }
}

/// The stack `draw` composites over `backdrop`, averaged over `samples` motion-blur sub-samples
/// as the CPU's `composite_styled` does.
fn average_samples(e: &mut Enc, backdrop: &GpuImage, samples: usize, draw: impl Fn(&mut Enc, usize, GpuImage) -> GpuImage) -> GpuImage {
    if samples <= 1 {
        return draw(e, 0, backdrop.clone());
    }
    let mut acc = e.zeros(backdrop.width, backdrop.height);
    let k = 1.0 / samples as f32;
    for i in 0..samples {
        let sample = draw(e, i, backdrop.clone());
        let opts = ops::WarpOptions { sampling: effectcraft_raster::Sampling::Nearest, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        acc = ops::warp(e, &acc, &sample, &effectcraft_geom::Mat3::IDENTITY, opts, Some(k));
    }
    acc
}

/// Draw an uploaded layer, quantising the result to `levels` when set.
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
    let sum = ops::shutter_sum(e, target, src, pl);
    ops::blend_at(e, target, (&sum.img, sum.origin), mode, opacity, pl.seed, levels)
}
