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
use crate::ops;
use crate::placement::Canvas;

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

/// A movie sink may consume the last 2D draw itself when it lies above the
/// reusable prefix and no colour transform follows that draw.
/// The sink is responsible for the final layer's bit-depth quantization.
/// The last argument describes the first actual draw and carries any
/// picture already read to establish coverage on a transparent root.
pub(crate) fn render_with_tail<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    comp_id: ItemId,
    t: Tick,
    mut defer: impl FnMut(&mut Enc, &EvalCtx<'a>, &'a Layer, DrawStart<'_>) -> bool,
) -> Option<GpuImage> {
    if r.opts.roi.is_some() && (cfg!(target_arch = "wasm32") || e.g.deferred.is_some()) {
        return None;
    }
    let ctx = r.eval_ctx(comp_id, t)?;
    let full = effectcraft_render::frame_size(ctx.comp.width, ctx.comp.height, r.opts.scale);
    let (w, h) = if r.opts.roi.is_some() {
        let size = roi_size(r, &ctx, full)?;
        // Swarm-preview (flag-off, upstream #4135's ROI economics):
        // decline a GPU ROI that saves too little of the frame to pay for
        // its own setup; the caller falls back to the CPU ROI path.
        // Counters/receipts are customizable via EFFECTCRAFT_SWARM_PREVIEW_*.
        let cfg = effectcraft_project::swarm_preview::SwarmPreviewConfig::from_env();
        if cfg.enabled {
            let mut counters = effectcraft_project::swarm_preview::Counters::default();
            match effectcraft_project::swarm_preview::roi_decision(u64::from(full.0) * u64::from(full.1), u64::from(size.0) * u64::from(size.1), cfg) {
                effectcraft_project::swarm_preview::RoiDecision::Accept { saved_pixels, .. } => {
                    counters.roi_accepted = 1;
                    counters.roi_pixels_saved = saved_pixels;
                    effectcraft_project::swarm_preview::record(cfg, &counters);
                }
                effectcraft_project::swarm_preview::RoiDecision::Decline { .. } => {
                    counters.roi_declined = 1;
                    effectcraft_project::swarm_preview::record(cfg, &counters);
                    if let Some(receipt) = counters.receipt(cfg) {
                        log::info!("swarm-preview gpu roi declined: {receipt}");
                    } else {
                        log::info!("swarm-preview declined GPU ROI under the configured savings policy");
                    }
                    return None;
                }
            }
        }
        size
    } else {
        full
    };
    if r.depth() > 16 || !e.g.fits(w, h) {
        return None;
    }
    let visible = r.gpu_draw_layers(&ctx, (w, h));
    // A hidden prefix needs no backdrop. A cached prefix does, even
    // when the movie tail is the only remaining layer to draw.
    let mut run = first_seen(r, &ctx, &visible, (w, h));
    let mut canvas = match crate::damage::draw(e, r, &ctx, (w, h), &visible[run.first..]) {
        Some((count, result)) => {
            run.next += count;
            result?
        }
        None => e.zeros(w, h),
    };
    let mut deferred = false;
    draw_layers(e, r, &ctx, &mut canvas, &visible, run, |e, layer, start| {
        deferred = r.depth() == 0
            && r.pipe().from_blend().is_none()
            && r.output_pipe().output().is_none()
            && r.output_pipe().output_hdr().is_none()
            && defer(e, &ctx, layer, start);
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
        if e.g.hdr_output
            && let Some(img) = ops::output_hdr(e, &canvas, lin, mode, enc)
        {
            canvas = match pipe.levels {
                Some(l) => ops::quantize(e, &img, l),
                None => img,
            };
        } else {
            on_cpu(e, &mut canvas, Canvas::Hdr, |img| {
                effectcraft_render::color::output_hdr(img, lin, mode, enc);
                pipe.quantize(img);
            })?;
        }
    }
    Some(canvas)
}

/// Run a CPU drawing step on the canvas (read back, draw, upload).
fn on_cpu(e: &mut Enc, canvas: &mut GpuImage, reason: Canvas, f: impl FnOnce(&mut Image)) -> Option<()> {
    e.g.placement.canvas(reason);
    let mut img = e.download(canvas)?;
    f(&mut img);
    *canvas = e.g.upload_image(&img)?;
    Some(())
}

fn draw_comp<'a>(e: &mut Enc, r: &Renderer<'a>, ctx: &EvalCtx<'a>, canvas: &mut GpuImage) -> Option<()> {
    let visible = r.visible_layers(ctx);
    let run = first_seen(r, ctx, &visible, (canvas.width, canvas.height));
    draw_layers(e, r, ctx, canvas, &visible, run, |_, _, _| false)
}

/// A covered prefix is never drawn. Pass the same decoded picture that
/// justified skipping it to the first actual draw, even after hidden reads.
pub(crate) enum Picture {
    Levels(Arc<effectcraft_render::disk_cache::Frame8>, f64),
    Float(effectcraft_render::FootagePicture),
}

impl Picture {
    pub(crate) fn read(r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Self> {
        if let Some((frame, scale)) = movie_levels(r, ctx, layer) { Some(Self::Levels(frame, scale)) } else { picture(r, ctx, layer).map(Self::Float) }
    }

    pub(crate) fn upload(&self, e: &mut Enc, direct: bool) -> Option<(GpuImage, f64)> {
        match self {
            Self::Levels(frame, scale) => {
                let img = if direct { e.cached_levels(frame).or_else(|| e.g.packed_movie_texture(frame))? } else { e.upload_levels(frame)? };
                Some((img, *scale))
            }
            Self::Float(p) => Some((e.g.upload_picture(&p.img, p.conversion)?, p.scale)),
        }
    }
}

pub(crate) struct DrawStart<'a> {
    pub first: bool,
    pub cover: Option<&'a Picture>,
}

struct VisibleRun {
    first: usize,
    next: usize,
    cover: Option<Picture>,
}

fn first_seen(r: &Renderer, ctx: &EvalCtx, visible: &[&Layer], size: (u32, u32)) -> VisibleRun {
    let solid = r.covered_below(ctx, visible, size);
    let above = &visible[solid..];
    // With linear blending the layer is drawn from another picture.
    let footage = if r.pipe().to_blend().is_some() { 0 } else { r.covered_by_footage(ctx, above, size, true) };
    let cover = if footage > 0
        && let Some(layer) = above.get(footage)
    {
        Picture::read(r, ctx, layer).filter(|p| match p {
            Picture::Levels(frame, _) => frame.width > 0 && frame.height > 0,
            Picture::Float(frame) => !frame.img.is_empty(),
        })
    } else {
        None
    };
    let first = if cover.is_some() { solid + footage } else { solid };
    log::trace!(target: "effectcraft_cover", "GPU visible={} hidden={first} solid={solid}", visible.len());
    r.read_hidden(ctx, &visible[..first]);
    VisibleRun { first, next: first, cover }
}

fn draw_layers<'a>(
    e: &mut Enc,
    r: &Renderer<'a>,
    ctx: &EvalCtx<'a>,
    canvas: &mut GpuImage,
    visible: &[&'a Layer],
    run: VisibleRun,
    mut defer: impl FnMut(&mut Enc, &'a Layer, DrawStart<'_>) -> bool,
) -> Option<()> {
    let levels = r.pipe().levels;
    let VisibleRun { first, next: mut i, mut cover } = run;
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
            let layer = visible[i];
            // An effect list with only disabled groups still follows the
            // effect walk. Only replace the ordinary plain picture read.
            let retained = cover.take().filter(|_| {
                i == first && !(layer.switches.effects && layer.effects().is_some_and(|fx| !fx.children.is_empty())) && !r.paired_effect_motion(ctx, layer)
            });
            let start = DrawStart { first: i == first, cover: retained.as_ref() };
            match r.collapsed(ctx, layer) {
                Some(collapsed) => draw_collapsed(e, r, ctx, layer, &collapsed, canvas)?,
                None if i + 1 == visible.len() && defer(e, layer, start) => return Some(()),
                None => {
                    if let Some(picture) = retained.as_ref() {
                        let uploaded = picture.upload(e, false)?;
                        composite_picture(e, r, ctx, layer, canvas, r.layer_opacity(ctx, layer), uploaded)?;
                        e.mem_gate();
                    } else {
                        draw_layer(e, r, ctx, layer, canvas)?;
                    }
                }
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
            None => on_cpu(e, canvas, Canvas::ThreeD, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    // Advanced 3D with layers on the 2D compositing path (blend modes, track mattes, Preserve
    // Transparency).
    if let Some(split) = r.split_adv_run(ctx, run, (canvas.width, canvas.height)) {
        match draw_split(e, r, ctx, &split, canvas) {
            Some(img) => *canvas = img,
            None => on_cpu(e, canvas, Canvas::ThreeD, |img| r.draw_3d_run(ctx, run, img))?,
        }
        return Some(());
    }
    match r.prepare_3d_run_windowed(ctx, run, (canvas.width, canvas.height)).and_then(|prep| crate::classic3d::draw_run(e, &prep, canvas)) {
        Some(img) => *canvas = img,
        None => on_cpu(e, canvas, Canvas::ThreeD, |img| r.draw_3d_run(ctx, run, img))?,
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
        return on_cpu(e, canvas, Canvas::Adjustment, |img| r.draw_layer_cpu(ctx, layer, img));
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
    if let Some(result) = resident_fx(e, r, ctx, layer) {
        return match result {
            Prepared::Ready((shape, img)) => composite_src(e, r, ctx, layer, &shape, img, canvas, opacity),
            Prepared::Empty => Some(()),
            Prepared::Failed => None,
        };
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

/// Once a layer has been consumed, distinguish a transparent result from
/// a device failure. Neither should ask the movie walker to read it again.
pub(crate) enum Prepared<T> {
    Ready(T),
    Empty,
    Failed,
}

/// The ordinary walk and the final movie pack must use the same effect
/// texture and its actual offset, including padding and budget limits.
/// None leaves the layer to the normal cached or CPU path.
pub(crate) fn resident_fx(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer) -> Option<Prepared<(Buf, GpuImage)>> {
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
    let mut analysis_input = None;
    let (src, offset, scale) = if let Some((src, scale)) = byte_picture(e, r, ctx, layer) {
        let origin = ctx.effect_bounds(layer).1;
        (src, origin.map(|v| v * scale), scale)
    } else if let Some(p) = picture(r, ctx, layer) {
        if p.img.is_empty() {
            return Some(Prepared::Empty);
        }
        let Some(src) = e.g.upload_picture(&p.img, p.conversion) else { return Some(Prepared::Failed) };
        (src, p.effect_offset, p.scale)
    } else {
        let input = r.layer_input(ctx, layer, 0)?;
        if input.img.is_empty() {
            return Some(Prepared::Empty);
        }
        let Some(src) = e.g.upload_buf(&input) else { return Some(Prepared::Failed) };
        let grid = (src, input.offset, input.scale);
        // Only upload_buf preserves the exact host pixels. Shared footage can
        // undergo a colour conversion or unpacking on its way to the texture.
        if (e.g.equalize_input || e.g.auto_grade_input || e.g.grain_input) && e.g.can_wait() {
            analysis_input = Some(input);
        }
        grid
    };
    let pipe = r.pipe();
    // `layer_input` is in effect space: run the stack there, then back to layer space.
    let mut fx = crate::effects::GpuFx::new(e, src, offset, scale, pipe.levels);
    fx.analysis_input = analysis_input;
    if isolated {
        fx.require_resident();
    }
    let origin = r.run_layer_effects_on(ctx, layer, &mut fx);
    let Some((mut img, mut offset, scale)) = fx.finish() else {
        return if isolated && e.g.check_health().is_ok() { None } else { Some(Prepared::Failed) };
    };
    offset = [offset[0] - origin[0] * scale, offset[1] - origin[1] * scale];
    if img.width == 0 || img.height == 0 {
        return Some(Prepared::Empty);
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
    Some(Prepared::Ready((shape, img)))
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
    Some(composite_picture(e, r, ctx, layer, canvas, opacity, (src, scale)))
}

fn composite_picture(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    canvas: &mut GpuImage,
    opacity: f32,
    (src, scale): (GpuImage, f64),
) -> Option<()> {
    // The placement only reads the buffer's size, offset and scale.
    let shape = Buf { img: Image { width: src.width, height: src.height, data: Vec::new() }, offset: [0.0; 2], scale };
    composite_src(e, r, ctx, layer, &shape, src, canvas, opacity)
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
        *canvas = place_on_canvas(e, canvas, &src, &at, layer.blend_mode, opacity, levels);
        return Some(());
    }
    // Plan the body first. Dense bodies keep the original evaluation order
    // and need no second source resident while they are being placed.
    if !layer.preserve_transparency
        && let Some((m, kind)) = track
        && m.is_active_at(ctx.time)
        && let Some(body) = ops::Isolation::new((canvas.width, canvas.height), &src, &at, 1.0)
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
                if let Some(track) = ops::Isolation::new((canvas.width, canvas.height), &mask, &pos, mo)
                    && let Some(out) = body.composite(e, canvas, (track, kind), layer.blend_mode, opacity, levels)
                {
                    *canvas = out;
                    return Some(());
                }
                Some((mask, pos, mo))
            }
        } else {
            None
        };
        let clear = e.zeros(canvas.width, canvas.height);
        let iso = place_uploaded(e, &clear, &src, &at, BlendMode::Normal, 1.0, None);
        drop(src);
        let mask = match prepared {
            Some((mask, pos, mo)) => place_uploaded(e, &clear, &mask, &pos, BlendMode::Normal, mo, None),
            None => clear,
        };
        return composite_iso_with(e, r, ctx, layer, iso, canvas, opacity, Some(mask), levels);
    }
    let clear = e.zeros(canvas.width, canvas.height);
    let iso = place_uploaded(e, &clear, &src, &at, BlendMode::Normal, 1.0, None);
    drop(src);
    composite_iso(e, r, ctx, layer, iso, canvas, opacity)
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
    let (w, h) = (canvas.width, canvas.height);
    let pipe = r.pipe();
    if r.gpu_export
        && pipe.from_blend().is_none()
        && pipe.to_blend().is_none()
        && let Some(patch) = ops::AdjustmentPatch::new(r, ctx, layer, (w, h), opacity)
    {
        let below = patch.input(e, canvas);
        let mut fx = crate::effects::GpuFx::new(e, below, [0.0; 2], r.opts.scale, pipe.levels);
        r.run_effects_on(ctx, layer, true, &mut fx);
        let (adjusted, offset, scale) = fx.finish()?;
        if (adjusted.width, adjusted.height) != patch.size || offset != [0.0; 2] || scale != r.opts.scale {
            return None;
        }
        patch.mix(e, canvas, &adjusted);
        return Some(());
    }
    let Some(foot) = r.adjustment_footprint(ctx, layer) else { return Some(()) };
    let matte = place(e, r, ctx, layer, &foot, &e.zeros(w, h), BlendMode::Normal, 1.0, None)?;
    let matte = track_matte(e, r, ctx, layer, matte, None)?;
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
        ops::adjust_mix(e, canvas, &adjusted, &matte, opacity)
    } else {
        // The adjusted comp is a layer in that mode over the comp below (#2618).
        let iso = ops::matte(e, &adjusted, &matte, effectcraft_project::MatteKind::Alpha);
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
    mut iso: GpuImage,
    canvas: &mut GpuImage,
    opacity: f32,
    matte_img: Option<GpuImage>,
    levels: Option<f32>,
) -> Option<()> {
    iso = track_matte(e, r, ctx, layer, iso, matte_img)?;
    if layer.preserve_transparency {
        iso = ops::preserve(e, &iso, canvas);
    }
    *canvas = ops::blend_full(e, canvas, &iso, layer.blend_mode, opacity, layer.id.0 as u32, levels);
    Some(())
}

/// `Renderer::apply_track_matte`: `img` (comp-sized) times the layer's track matte, if it has
/// one; `matte_img` as in [`composite_iso_with`].
fn track_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, img: GpuImage, matte_img: Option<GpuImage>) -> Option<GpuImage> {
    let Some((m, kind)) = r.track_matte(ctx, layer) else { return Some(img) };
    let mimg = match matte_img.filter(|i| (i.width, i.height) == (img.width, img.height)) {
        Some(i) => i,
        None => placed_matte(e, r, ctx, m, (img.width, img.height), false)?.0,
    };
    Some(ops::matte(e, &img, &mimg, kind))
}

/// Only the movie packer accepts an offset matte. Decide after reading
/// the buffer once so dense and unsupported placements share the upload.
pub(crate) fn placed_matte(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, m: &Layer, (w, h): (u32, u32), crop: bool) -> Option<(GpuImage, [u32; 2])> {
    if m.is_active_at(ctx.time)
        && let Some(mb) = r.layer_buf(ctx, m)
        && !mb.img.is_empty()
    {
        let opacity = ctx.opacity(m) as f32;
        if opacity <= 0.0 {
            return Some((e.zeros(w, h), [0; 2]));
        }
        let src = e.g.upload_buf(&mb)?;
        let at = r.placement(ctx, m, &mb);
        if crop && let Some(track) = ops::Isolation::new((w, h), &src, &at, opacity) {
            return Some(track.into_crop(e));
        }
        let blank = e.zeros(w, h);
        return Some((place_uploaded(e, &blank, &src, &at, BlendMode::Normal, opacity, None), [0; 2]));
    }
    Some((e.zeros(w, h), [0; 2]))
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

/// Draw a processed layer buffer onto `target` (transform, motion blur sub-samples), quantising
/// the result to `levels` when set.
#[allow(clippy::too_many_arguments)]
fn place(
    e: &mut Enc,
    r: &Renderer,
    ctx: &EvalCtx,
    layer: &Layer,
    buf: &Arc<Buf>,
    target: &GpuImage,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> Option<GpuImage> {
    if buf.img.is_empty() || opacity <= 0.0 {
        return Some(target.clone());
    }
    let src = e.g.upload_buf(buf)?;
    Some(place_uploaded(e, target, &src, &r.placement(ctx, layer, buf), mode, opacity, levels))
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
    // This caller keeps its original picture, including transparent
    // targets shared between several isolated passes.
    place_on_canvas(e, &mut target.clone(), src, pl, mode, opacity, levels)
}

fn place_on_canvas(
    e: &mut Enc,
    target: &mut GpuImage,
    src: &GpuImage,
    pl: &effectcraft_render::Placement,
    mode: BlendMode,
    opacity: f32,
    levels: Option<f32>,
) -> GpuImage {
    if let [m] = pl.matrices.as_slice() {
        return ops::warp_canvas(e, target, src, m, ops::WarpOptions { sampling: pl.sampling, mode, opacity, seed: pl.seed }, levels);
    }
    if let Some(blended) = ops::blend_shutter(e, target, src, pl, mode, opacity, levels) {
        return blended;
    }
    let acc = e.zeros(target.width, target.height);
    let acc = ops::accumulate_warps(e, acc, src, &pl.matrices, pl.sampling);
    ops::blend_full(e, target, &acc, mode, opacity, pl.seed, levels)
}
