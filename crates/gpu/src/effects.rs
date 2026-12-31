//! GPU effects: the same steps as the CPU effects in `effectcraft-effects` (padding, blur
//! radii, parameter conversions), with the pixel loops as compute kernels.

mod pass_batch;

use std::borrow::Borrow;

use effectcraft_effects::{Buf, EffectCtx};
use effectcraft_raster::Sampling;
use effectcraft_render::FxStep;

use crate::context::{Enc, GpuImage, KernelImages, Params};
use crate::ops;

/// Effects [`apply`] implements (the registry's GPU badges, `effectcraft_effects::is_gpu_effect`,
/// must match), plus the expression controls (pass-throughs).
pub fn supports(id: &str) -> bool {
    id.starts_with("ec.control.") || DIRECT.contains(&id) || crate::fx_lut::IDS.contains(&id) || MODULES.iter().any(|(ids, _)| ids.contains(&id))
}

const DIRECT: &[&str] = effectcraft_effects::gpu_ids::DIRECT;

type FxApply = fn(&mut Enc, &str, &EffectCtx, GBuf) -> Option<GBuf>;

const MODULES: &[(&[&str], FxApply)] = &[
    (crate::fx_color::IDS, crate::fx_color::apply),
    (crate::fx_distort::IDS, crate::fx_distort::apply),
    (crate::fx_generate::IDS, crate::fx_generate::apply),
    (crate::fx_key::IDS, crate::fx_key::apply),
    (crate::fx_stylize::IDS, crate::fx_stylize::apply),
    (crate::fx_noise::IDS, crate::fx_noise::apply),
    (crate::fx_tone::IDS, crate::fx_tone::apply),
    (crate::fx_warp::IDS, crate::fx_warp::apply),
    (crate::fx_extra::IDS, crate::fx_extra::apply),
    (crate::fx_depth::IDS, crate::fx_depth::apply),
    (crate::fx_sim::IDS, crate::fx_sim::apply),
    (crate::fx_particles::IDS, crate::fx_particles::apply),
    (crate::fx_vr::IDS, crate::fx_vr::apply),
    (crate::fx_light::IDS, crate::fx_light::apply),
    (crate::fx_transition::IDS, crate::fx_transition::apply),
    (crate::fx_text::IDS, crate::fx_text::apply),
    (crate::fx_time::IDS, crate::fx_time::apply),
    (crate::fx_pixel2::IDS, crate::fx_pixel2::apply),
    (crate::fx_gen2::IDS, crate::fx_gen2::apply),
];

/// A layer buffer on the GPU (see [`Buf`]).
#[derive(Clone)]
pub(crate) struct GBuf {
    pub img: GpuImage,
    pub offset: [f64; 2],
    pub scale: f64,
}

impl GBuf {
    /// [`effectcraft_effects::Buf::cover`] on the device; `None` when it can't hold it.
    pub fn cover(&mut self, e: &mut Enc, size: [f64; 2]) -> Option<()> {
        let Some((dx, dy, w, h)) = effectcraft_effects::cover_plan(self.offset, self.scale, size, self.img.width, self.img.height) else { return Some(()) };
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, dx, dy);
        self.img = out;
        self.offset[0] += dx as f64;
        self.offset[1] += dy as f64;
        Some(())
    }

    pub fn to_px(&self, p: [f64; 2]) -> (f64, f64) {
        (p[0] * self.scale + self.offset[0], p[1] * self.scale + self.offset[1])
    }

    /// Buf::pad_sides: grow by transparent pixels (left, top, right, bottom).
    pub fn pad_sides(&mut self, e: &mut Enc, sides: [u32; 4]) -> Option<()> {
        let [l, t, r, b] = sides;
        if l == 0 && t == 0 && r == 0 && b == 0 {
            return Some(());
        }
        let (w, h) = (self.img.width.checked_add(l)?.checked_add(r)?, self.img.height.checked_add(t)?.checked_add(b)?);
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, l, t);
        self.img = out;
        self.offset[0] += l as f64;
        self.offset[1] += t as f64;
        Some(())
    }

    /// Buf::pad: grow by `pad` transparent pixels on every side.
    pub fn pad(&mut self, e: &mut Enc, pad: u32) -> Option<()> {
        let pad = effectcraft_effects::pad_within_budget(self.img.width, self.img.height, pad);
        if pad == 0 {
            return Some(());
        }
        let (w, h) = (self.img.width + 2 * pad, self.img.height + 2 * pad);
        if !e.g.fits(w, h) {
            return None;
        }
        let out = e.image(w, h);
        e.copy_into(&self.img, &out, pad, pad);
        self.img = out;
        self.offset[0] += pad as f64;
        self.offset[1] += pad as f64;
        Some(())
    }
}

/// Keep a handle to the last valid texture until the next effect and its depth
/// conversion both succeed. Cloning a GBuf shares its GPU lease, not its pixels.
fn advance(
    e: &mut Enc,
    chain: &[FxStep],
    b: &mut GBuf,
    levels: Option<f32>,
    resident_only: bool,
    original: Option<&GBuf>,
    mut uploaded: Option<impl Borrow<Buf>>,
) -> usize {
    e.take_missing();
    let mut i = 0;
    while let Some(step) = chain.get(i) {
        // Only the first operation sees the pixels that were uploaded. Take
        // them even for a multi-effect dispatch and release them immediately.
        let analysis_input =
            uploaded.take().filter(|_| crate::fx_tone::IDS.contains(&step.spec.id) || (e.g.grain_input && step.spec.id == "ec.noise.removegrain"));
        let (count, next) = if let Some((count, img)) = grade_chain(e, &chain[i..], &b.img, levels) {
            (count, Some(GBuf { img, offset: b.offset, scale: b.scale }))
        } else {
            let run = |e: &mut Enc| apply(e, step.spec.id, &step.ctx, b.clone(), original, levels, analysis_input.as_ref().map(Borrow::borrow));
            (1, if resident_only { e.without_downloads(run) } else { run(e) })
        };
        drop(analysis_input);
        let Some(mut next) = next else {
            log::trace!("GPU effect declined at {i}: {}", step.spec.id);
            e.take_missing();
            return i;
        };
        e.mem_gate();
        if e.take_missing() {
            log::trace!("GPU kernel unavailable at {i}: {}", step.spec.id);
            return i;
        }
        if let Some(l) = levels {
            log::trace!("GPU post-effect depth {}: levels={l} dispatch={}", step.spec.id, next.img.levels != Some(l));
            next.img = ops::quantize(e, &next.img, l);
            if e.take_missing() {
                log::trace!("GPU quantizer unavailable at {i}: {}", step.spec.id);
                return i;
            }
        }
        *b = next;
        i += count;
    }
    chain.len()
}

/// Skip speculative uploads when the first step already requires CPU controls.
fn needs_cpu(steps: &[FxStep]) -> bool {
    steps.first().is_some_and(|s| !effectcraft_effects::catalog::gpu_supported(s.spec.id, &s.ctx))
}

/// Only the first step has a known input extent here. Later steps check their
/// actual resident image, without speculating about intervening effects.
fn declines_upload(g: &crate::GpuContext, steps: &[FxStep], buf: &Buf) -> bool {
    (g.upload_staging().limits.is_some() || g.direct_blur_map.is_some())
        && steps
            .first()
            .is_some_and(|s| s.spec.id == "ec.blur.compound" && crate::fx_noise::compound_plan(g, &s.ctx, buf.img.width, buf.img.height, buf.scale).is_none())
}

pub(crate) enum ChainMode {
    Atomic,
    Prefix { original_input: bool },
}

/// Run a chain of GPU effects (one upload, one readback), quantising after each when `levels`
/// is set. Deferred keys always describe the entire chain, even for prefix callers.
pub(crate) fn run_chain(e: &mut Enc, chain: &[FxStep], buf: &Buf, levels: Option<f32>, mode: ChainMode) -> Option<(usize, Buf)> {
    if !e.g.can_readback() || buf.img.is_empty() || needs_cpu(chain) || declines_upload(e.g, chain, buf) {
        return None;
    }
    // Deferred readbacks (a browser worker): served by key once the bytes arrived.
    let deferred = e.g.deferred.clone();
    let original_input = matches!(mode, ChainMode::Prefix { original_input: true });
    let key = deferred.as_ref().map(|_| crate::deferred::chain_key(chain, buf, levels, original_input));
    if let (Some(d), Some(k)) = (&deferred, key) {
        match d.lookup(k) {
            crate::deferred::Lookup::Ready(r) => return r.and_then(readback_buf).map(|out| (chain.len(), out)),
            crate::deferred::Lookup::InFlight => {
                d.miss();
                return Some((chain.len(), buf.clone()));
            }
            crate::deferred::Lookup::Absent => {}
        }
    }
    let misses = deferred.as_ref().map(|d| d.misses());
    let mut b = GBuf { img: e.g.upload_image(&buf.img)?, offset: buf.offset, scale: buf.scale };
    // Only retain the upload if a composite in this run will actually need it.
    // An upload after a CPU barrier may already include arbitrary effects.
    let keep_original = original_input && chain.iter().any(|s| s.spec.id == "ec.channel.cccomposite");
    let original = keep_original.then(|| b.clone());
    let input = deferred.is_none().then_some(buf);
    let done = advance(e, chain, &mut b, levels, false, original.as_ref(), input);
    if done < chain.len() && (matches!(mode, ChainMode::Atomic) || done == 0 || deferred.is_some()) {
        return None;
    }
    if let (Some(d), Some(k)) = (&deferred, key) {
        // Data the kernels fetched through the effect host missed meanwhile: not genuine.
        if Some(d.misses()) != misses {
            d.miss();
            return Some((chain.len(), buf.clone()));
        }
        // The placeholder (the input) keeps this pass cheap; the next pass gets the result.
        return match e.read_keyed(&b.img, k, b.offset, b.scale) {
            Some(r) => r.and_then(readback_buf).map(|out| (chain.len(), out)),
            None => Some((chain.len(), buf.clone())),
        };
    }
    let img = e.download(&b.img)?;
    Some((done, Buf { img, offset: b.offset, scale: b.scale }))
}

/// A layer buffer from deferred readback bytes (RGBA f32).
fn readback_buf(r: crate::deferred::Readback) -> Option<Buf> {
    let mut img = effectcraft_raster::Image::new(r.width, r.height);
    let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut img.data);
    (dst.len() == r.bytes.len()).then(|| dst.copy_from_slice(&r.bytes))?;
    Some(Buf { img, offset: r.offset, scale: r.scale })
}

/// An effect stack running on a GPU-resident image (adjustment layers): GPU chains stay on
/// the device. Consecutive CPU effects share one download and one upload.
pub(crate) struct GpuFx<'e, 'g> {
    e: &'e mut Enc<'g>,
    // At most one copy is live. Neither means a failed step.
    b: Option<GBuf>,
    host: Option<Buf>,
    /// One-shot analysis source for the first step of a direct layer upload.
    pub(crate) analysis_input: Option<std::sync::Arc<Buf>>,
    // A shared lease on the pre-effect texture, taken after cover or alignment.
    original: Option<GBuf>,
    levels: Option<f32>,
    require_resident: bool,
}

impl<'e, 'g> GpuFx<'e, 'g> {
    pub fn new(e: &'e mut Enc<'g>, img: GpuImage, offset: [f64; 2], scale: f64, levels: Option<f32>) -> Self {
        e.stack = e.g.placement.begin();
        GpuFx { e, b: Some(GBuf { img, offset, scale }), host: None, analysis_input: None, original: None, levels, require_resident: false }
    }

    /// The caller can restart on its original CPU buffer if any step declines. Avoid
    /// downloading an input that is already available there.
    pub fn require_resident(&mut self) {
        self.require_resident = true;
    }

    fn upload_pending(&mut self) -> Option<Buf> {
        let buf = self.host.take()?;
        self.b = self.e.g.upload_image(&buf.img).map(|img| GBuf { img, offset: buf.offset, scale: buf.scale });
        Some(buf)
    }

    fn advance_uploaded(&mut self, steps: &[FxStep], pending: Option<Buf>) -> usize {
        let Some(b) = &mut self.b else { return 0 };
        // Take even for a different first effect. Equal dimensions after a
        // grade don't prove pixel identity. Before step one only cover/align
        // can change the upload, and both grow the grid when they do.
        let source = self.analysis_input.take().filter(|src| {
            let first = steps.first().map(|s| s.spec.id);
            let enabled = match first {
                Some("ec.noise.removegrain") => self.e.g.grain_input,
                // Shadow/Highlight can still need the adjusted texture for clipping.
                // Keep isolated draws on their existing early-decline path.
                Some("ec.color.shadowhighlight") => self.e.g.auto_grade_input && !self.require_resident,
                Some("ec.color.equalize") => self.e.g.equalize_input,
                Some("ec.color.autolevels" | "ec.color.autocontrast" | "ec.color.autocolor") => self.e.g.auto_grade_input,
                _ => false,
            };
            let same_grid = (src.img.width, src.img.height) == (b.img.width, b.img.height) && src.offset == b.offset && src.scale == b.scale;
            log::trace!("GPU analysis upload: first={first:?} enabled={enabled} same_grid={same_grid}");
            enabled && same_grid
        });
        if let Some(src) = source {
            return advance(self.e, steps, b, self.levels, self.require_resident, self.original.as_ref(), Some(src));
        }
        advance(self.e, steps, b, self.levels, self.require_resident, self.original.as_ref(), pending)
    }

    /// The result: (image, offset, scale); `None` when a step failed.
    pub fn finish(mut self) -> Option<(GpuImage, [f64; 2], f64)> {
        drop(self.upload_pending());
        if let Some(stack) = self.e.stack.take() {
            self.e.g.placement.finish(stack, self.b.is_some());
        }
        self.b.map(|b| (b.img, b.offset, b.scale))
    }

    fn accepted_prefix(&mut self, done: usize, requested: usize) -> usize {
        if let Some(stack) = &mut self.e.stack {
            stack.accepted(done, requested);
        }
        done
    }
}

impl effectcraft_render::FxTarget for GpuFx<'_, '_> {
    fn gpu(&mut self, steps: &[FxStep]) -> bool {
        if self.host.as_ref().is_some_and(|buf| declines_upload(self.e.g, steps, buf)) {
            return false;
        }
        let input = self.upload_pending().filter(|_| !self.require_resident && self.e.g.can_wait());
        let Some(original) = self.b.clone() else { return false };
        if self.advance_uploaded(steps, input) == steps.len() {
            return true;
        }
        self.b = Some(original);
        false
    }

    fn gpu_prefix(&mut self, steps: &[FxStep], _original_input: bool) -> usize {
        // Include preflight refusals even when no kernel gets to run.
        if let Some(stack) = &mut self.e.stack {
            stack.requests += 1;
        }
        if self.require_resident {
            // An isolated draw that declines restarts from its CPU source.
            let done = if self.gpu(steps) { steps.len() } else { 0 };
            return self.accepted_prefix(done, steps.len());
        }
        if needs_cpu(steps) || self.host.as_ref().is_some_and(|buf| declines_upload(self.e.g, steps, buf)) {
            return 0;
        }
        let input = self.upload_pending().filter(|_| self.e.g.can_wait());
        let done = self.advance_uploaded(steps, input);
        self.accepted_prefix(done, steps.len())
    }

    fn cpu(&mut self, f: &mut dyn FnMut(Buf) -> Buf) {
        self.analysis_input = None;
        if self.require_resident {
            self.b = None;
            self.host = None;
            return;
        }
        let input = match self.host.take() {
            Some(buf) => buf,
            None => {
                let Some(b) = self.b.take() else { return };
                let Some(img) = self.e.download(&b.img) else { return };
                Buf { img, offset: b.offset, scale: b.scale }
            }
        };
        // The renderer still quantises inside each callback. Preserve the
        // device size check even if a later effect would shrink the image.
        if let Some(stack) = &mut self.e.stack {
            stack.cpu_callbacks += 1;
        }
        let out = f(input);
        self.host = self.e.g.fits(out.img.width, out.img.height).then_some(out);
    }

    fn capture_original(&mut self) -> Option<Buf> {
        self.original = self.b.clone();
        self.host.clone()
    }

    fn read_original(&mut self) -> Option<Buf> {
        let source = self.original.as_ref()?;
        if !self.require_resident
            && (self.b.is_some() || self.host.is_some())
            && let Some(img) = self.e.download(&source.img)
        {
            return Some(Buf { img, offset: source.offset, scale: source.scale });
        }
        // A composite without the original would silently use its current input.
        self.b = None;
        self.host = None;
        None
    }

    /// GBuf::cover, like `pad`: a bigger texture with the old one copied into place, no
    /// readback. Decline the stack if the device cannot cover all required pixels.
    fn cover(&mut self, size: [f64; 2]) {
        drop(self.upload_pending());
        let Some(mut b) = self.b.take() else { return };
        if b.cover(self.e, size).is_some() {
            self.b = Some(b);
        }
    }

    /// [`effectcraft_effects::Buf::align`] on the device: a texture grown left/top, the old one
    /// copied in. Decline when the device cannot maintain the required phase.
    fn align(&mut self, size: [f64; 2]) {
        drop(self.upload_pending());
        let Some(b) = self.b.take() else { return };
        let out = match effectcraft_effects::align_plan(b.offset, b.scale, size, b.img.width, b.img.height) {
            Some((l, t)) if self.e.g.fits(b.img.width + l, b.img.height + t) => {
                let img = self.e.image(b.img.width + l, b.img.height + t);
                self.e.copy_into(&b.img, &img, l, t);
                GBuf { img, offset: [b.offset[0] + l as f64, b.offset[1] + t as f64], scale: b.scale }
            }
            Some(_) => return,
            None => b,
        };
        self.b = Some(out);
    }
}

fn apply(e: &mut Enc, id: &str, ctx: &EffectCtx, b: GBuf, original: Option<&GBuf>, levels: Option<f32>, analysis_input: Option<&Buf>) -> Option<GBuf> {
    // Controls the kernels do not implement render on the CPU.
    if !effectcraft_effects::catalog::gpu_supported(id, ctx) {
        return None;
    }
    if let Some(input) = analysis_input {
        if id == "ec.noise.removegrain" {
            return crate::fx_noise::remove_grain(e, ctx, b, crate::fx_noise::GrainSample::Upload(input));
        }
        return crate::fx_tone::apply_with_input(e, id, ctx, b, analysis_input);
    }
    match id {
        "ec.channel.cccomposite" => crate::fx_pixel2::point(e, id, ctx, b, original),
        "ec.blur.gaussian" => gaussian(e, ctx, b),
        "ec.blur.fastbox" => box_blur(e, ctx, b),
        "ec.blur.directional" => directional(e, ctx, b),
        "ec.stylize.glow" if crate::fx_stylize::glow_extra(ctx) => crate::fx_stylize::glow(e, ctx, b),
        "ec.distort.transform" if crate::fx_stylize::transform_blur(ctx) => crate::fx_stylize::transform(e, ctx, b),
        "ec.stylize.glow" => glow(e, ctx, b),
        "ec.perspective.dropshadow" => drop_shadow(e, ctx, b),
        "ec.distort.transform" => transform(e, ctx, b),
        "ec.color.curves" => curves(e, ctx, b, levels),
        _ if crate::fx_lut::IDS.contains(&id) => {
            // Opt in at process start until exact parity is established across adapters.
            static FUSE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_GPU_LUT_STORE").is_some_and(|v| v == "1"));
            crate::fx_lut::apply(e, id, ctx, b, levels.filter(|l| matches!(*l, 255.0 | 32768.0) && *FUSE))
        }
        "ec.color.huesaturation" if !effectcraft_effects::huesat_ranges_identity(ctx) => crate::fx_tone::hue_saturation(e, ctx, b),
        "ec.color.levels" if !effectcraft_effects::levels_channels_identity(ctx) => crate::fx_tone::levels(e, ctx, b),
        "ec.channel.invert" if (4..=11).contains(&ctx.params.e("channel")) => crate::fx_tone::invert(e, ctx, b),
        "ec.noise.fractal" if crate::fx_noise::fractal_extra(ctx) => crate::fx_noise::fractal(e, ctx, b, false),
        _ if id.starts_with("ec.control.") => Some(b),
        _ => match MODULES.iter().find(|(ids, _)| ids.contains(&id)) {
            Some((_, run)) => run(e, id, ctx, b),
            None => pointwise(e, id, ctx, b, levels),
        },
    }
}

/// A same-size per-pixel kernel over `src` (the buffer's size).
pub(crate) fn kernel(e: &mut Enc, entry: &str, p: &Params, src: &GpuImage, aux: Option<&GpuImage>, data: Option<&wgpu::Buffer>) -> GpuImage {
    let out = e.scratch(src.width, src.height);
    e.pixels(entry, p, src, aux, &out, data);
    out
}

/// A same-size per-pixel kernel over the buffer, with an optional aux image.
pub(crate) fn run(e: &mut Enc, entry: &str, p: &Params, mut b: GBuf, aux: Option<&GpuImage>, data: Option<&wgpu::Buffer>) -> Option<GBuf> {
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels(entry, p, &b.img, aux, &out, data);
    b.img = out;
    Some(b)
}

/// [`run`] with no aux image.
pub(crate) fn run_no_aux(e: &mut Enc, entry: &str, p: &Params, mut b: GBuf, data: Option<&wgpu::Buffer>) -> Option<GBuf> {
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels(entry, p, &b.img, None, &out, data);
    b.img = out;
    Some(b)
}

// blurs

/// Horizontal passes with radii `rx`, then vertical passes with radii `ry` (raster::blur).
pub(crate) fn box_passes(e: &mut Enc, img: &GpuImage, rx: &[usize], ry: &[usize], repeat: bool) -> GpuImage {
    let mut cur = img.clone();
    let passes = rx.iter().map(|&r| (false, r)).chain(ry.iter().map(|&r| (true, r))).filter(|p| p.1 > 0);
    for (vertical, r) in passes {
        // Vertical sums restart every `block` rows as the CPU's do; a row is one running sum, as
        // on the CPU (restarting it rounds differently). A radius that reaches past the whole
        // column without Repeat Edge Pixels starts every block from the same sum, the column's,
        // and the sum never changes inside it, so one block gives the same pixels without
        // re-summing the column once per block (#3460's padded 4096-row buffer at Blurriness
        // 30000 was 16 times the work, and slow enough on software Vulkan to time the readback out).
        let block = if !vertical {
            cur.width.max(1)
        } else if !repeat && r + 1 >= cur.height as usize {
            cur.height.max(1)
        } else {
            (4 * r).clamp(32, 256) as u32
        };
        let (lines, n) = if vertical { (cur.width, cur.height) } else { (cur.height, cur.width) };
        let mut p = Params::default();
        p.u[0] = [r as u32, repeat as u32, block, 0];
        let out = e.scratch(cur.width, cur.height);
        e.dispatch(
            if vertical { "box_v" } else { "box_h" },
            &p,
            crate::context::KernelImages { src: &cur, aux: None, out: &out },
            None,
            (lines.div_ceil(64), n.div_ceil(block)),
        );
        cur = out;
    }
    cur
}

/// raster::gaussian_blur (3 box passes per axis).
pub(crate) fn gaussian_blur(e: &mut Enc, img: &GpuImage, sx: f64, sy: f64, repeat: bool) -> GpuImage {
    let rx = if sx > 0.05 { effectcraft_raster::blur::box_radii(sx, 3) } else { vec![] };
    let ry = if sy > 0.05 { effectcraft_raster::blur::box_radii(sy, 3) } else { vec![] };
    box_passes(e, img, &rx, &ry, repeat)
}

pub(crate) fn dims_xy(dim: u32) -> (f64, f64) {
    match dim {
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        _ => (1.0, 1.0),
    }
}

pub(crate) fn f4(v: [f64; 4]) -> [f32; 4] {
    v.map(|x| x as f32)
}

/// Small Gaussian Blur uses the sampled kernel from raster::blur::gauss_pass (#1939).
/// Normalize in f64 before packing the uniform. Other effects intentionally use box passes.
fn sampled_gaussian(e: &mut Enc, img: &GpuImage, sx: f64, sy: f64, repeat: bool) -> Option<GpuImage> {
    let mut cur = img.clone();
    for (horizontal, sigma) in [(true, sx), (false, sy)] {
        if sigma.is_nan() || sigma <= 1e-3 {
            continue;
        }
        let radius = (sigma * 3.0).ceil() as i32;
        // The CPU cutoff is sigma < 3. Decline if a future cutoff exceeds this tap budget.
        if radius > 9 || !e.g.has_kernel("gaussian_sampled") {
            return None;
        }
        let mut taps = [0.0_f64; 19];
        let taps = &mut taps[..(2 * radius + 1) as usize];
        for (tap, i) in taps.iter_mut().zip(-radius..=radius) {
            *tap = (-f64::from(i * i) / (2.0 * sigma * sigma)).exp();
        }
        let sum: f64 = taps.iter().sum();
        let mut p = Params::default();
        p.u[0] = [horizontal as u32, repeat as u32, radius as u32, 0];
        for (dst, tap) in p.f.iter_mut().flatten().zip(taps.iter()) {
            *dst = (tap / sum) as f32;
        }
        cur = kernel(e, "gaussian_sampled", &p, &cur, None, None);
    }
    Some(cur)
}

fn gaussian(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let s = ctx.params.f("blurriness").max(0.0) * 0.5 * b.scale;
    if s <= 0.0 {
        return Some(b);
    }
    let (kx, ky) = dims_xy(ctx.params.e("dimensions"));
    let repeat = ctx.params.b("repeatEdge");
    if !repeat && !ctx.adjustment {
        b.pad(e, (s * 3.0).ceil() as u32)?;
    } else if repeat && !ctx.adjustment {
        // The edge it repeats is the layer's, not the painted content's (#1205).
        b.cover(e, ctx.layer_size)?;
    }
    let (sx, sy) = (s * kx, s * ky);
    b.img = if effectcraft_raster::gaussian_is_exact(sx, sy) {
        sampled_gaussian(e, &b.img, sx, sy, repeat || ctx.adjustment)?
    } else {
        gaussian_blur(e, &b.img, sx, sy, repeat || ctx.adjustment)
    };
    Some(b)
}

fn box_blur(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let radius = (ctx.params.f("radius") * b.scale).max(0.0);
    // Fractional radii blend two integer radii on the CPU (#1939).
    // The shader also needs its signed diameter 2*r+1 to fit in i32.
    if radius.floor() > f64::from(i32::MAX / 2) || radius - radius.floor() >= 1e-4 {
        return None;
    }
    let r = radius.floor() as usize;
    if r == 0 {
        return Some(b);
    }
    let it = ctx.params.f("iterations").round().clamp(1.0, 50.0) as usize;
    let (kx, ky) = dims_xy(ctx.params.e("dimensions"));
    let repeat = ctx.params.b("repeatEdge");
    if !repeat && !ctx.adjustment {
        b.pad(e, effectcraft_effects::blur_pad(r, it))?;
    } else if repeat && !ctx.adjustment {
        // The edge it repeats is the layer's, not the painted content's (#1205).
        b.cover(e, ctx.layer_size)?;
    }
    b.img = box_passes(e, &b.img, &vec![r * kx as usize; it], &vec![r * ky as usize; it], repeat || ctx.adjustment);
    Some(b)
}

// A tap travels at most half the length along the axis. Bound the projection
// using the actual shader parameters, allowing for rounded division and
// products, then leave a bilinear neighbour and a pixel for coordinate rounding.
fn directional_inset(pad: u32, axis: f32, length: f32) -> u32 {
    let travel = 0.5 * f64::from(length) * f64::from(axis.abs());
    let reach = (travel * (1.0 + 16.0 * f64::from(f32::EPSILON))).ceil() as u32;
    pad.saturating_sub(reach.saturating_add(2))
}

fn directional(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let len = ctx.params.f("length") * b.scale;
    let angle = ctx.params.f("direction");
    if !len.is_finite() || len < 0.5 || !angle.is_finite() {
        return Some(b);
    }
    // Leave room in the shader's signed texel addresses for the image
    // coordinate, half-length displacement and origin subtraction.
    if len > f64::from(i32::MAX) {
        return None;
    }
    let (w, h) = (b.img.width, b.img.height);
    let pad = if ctx.adjustment {
        0
    } else {
        let want = (len.ceil() as u32).saturating_add(1);
        let limit = effectcraft_raster::MAX_PADDED_SIDE.saturating_sub(w.max(h)) / 2;
        effectcraft_effects::pad_within_budget(w, h, want).min(limit)
    };
    let (w, h) = (w.checked_add(2 * pad)?, h.checked_add(2 * pad)?);
    if !e.g.fits(w, h) {
        return None;
    }
    let a = angle.to_radians();
    let n = (len.ceil() as u32).min(128) * 2 + 1;
    let (dx, dy, length) = (a.sin() as f32, -a.cos() as f32, len as f32);
    let [x, y] = [dx, dy].map(|axis| directional_inset(pad, axis, length));
    let (width, height) = (w - 2 * x, h - 2 * y);
    let mut p = Params::default();
    p.f[0] = [dx, dy, length, n as f32];
    p.u[0] = [x, y, pad, 0];
    // Only invert long sweeps across a smaller source. Dense layers and
    // adjustments keep the uniform loop. A zero inverse disables that axis.
    if pad != 0 {
        let inverse = |axis: f32, side: u32| {
            let sweep = axis * length;
            if sweep.abs() > side.max(32) as f32 { (n - 1) as f32 / sweep } else { 0.0 }
        };
        p.f[1] = [inverse(dx, b.img.width), inverse(dy, b.img.height), 0.0, 0.0];
    }
    // The output still owns the full effect extent. Unwritten margins must
    // be clear even if the allocator hands back a previously used texture.
    let out = if x == 0 && y == 0 { e.scratch(w, h) } else { e.image(w, h) };
    let groups = (width.div_ceil(16), height.div_ceil(16));
    e.dispatch("directional", &p, KernelImages { src: &b.img, aux: None, out: &out }, None, groups);
    b.img = out;
    b.offset[0] += f64::from(pad);
    b.offset[1] += f64::from(pad);
    Some(b)
}

fn glow(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    // Other Glow Operations and the Arbitrary Map render on the CPU.
    if ctx.params.e("colors") == 2 || effectcraft_effects::glow_operation(ctx) != effectcraft_color::BlendMode::Add {
        return None;
    }
    let thr = ctx.params.f("threshold") as f32 / 100.0;
    let radius = ctx.params.f("radius") * b.scale;
    let intensity = ctx.params.f("intensity") as f32;
    let use_colors = ctx.params.e("colors") == 1;
    let ca = ctx.params.color("colorA");
    let cb = ctx.params.color("colorB");
    let (kx, ky) = dims_xy(ctx.params.e("glowDimensions"));
    if !ctx.adjustment {
        b.pad(e, ((radius * 1.5).ceil() as u32).saturating_add(2))?;
    }
    let mut p = Params::default();
    p.u[0] = [use_colors as u32, (ctx.params.e("based") == 0) as u32, ctx.params.e("colorLooping"), 0];
    p.f[0] = [thr, ctx.params.f("colorLoops") as f32, (ctx.params.f("colorPhase") / 360.0) as f32, ctx.params.f("abMidpoint") as f32 / 100.0];
    p.f[1] = ca;
    p.f[2] = cb;
    let bright = e.image(b.img.width, b.img.height);
    e.pixels("glow_bright", &p, &b.img, None, &bright, None);
    let s = effectcraft_effects::glow_sigma(radius);
    let blurred = gaussian_blur(e, &bright, s * kx, s * ky, false);
    let mut p = Params::default();
    p.u[0][0] = ctx.params.e("operation").min(2);
    p.u[0][1] = (ctx.params.e("based") == 0) as u32;
    p.f[0][0] = intensity;
    let out = e.scratch(b.img.width, b.img.height);
    e.pixels("glow_combine", &p, &b.img, Some(&blurred), &out, None);
    b.img = out;
    Some(b)
}

fn drop_shadow(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    let color = ctx.params.color("color");
    let opacity = ctx.params.f("opacity") as f32 / 100.0;
    let dir = ctx.params.f("direction").to_radians();
    let dist = ctx.params.f("distance") * b.scale;
    let soft = ctx.params.f("softness") * b.scale;
    let only = ctx.params.b("shadowOnly");
    let pad = effectcraft_effects::drop_shadow_pad(dist, soft);
    if !ctx.adjustment {
        // A margin cut to the pixel budget: the CPU blurs on past the buffer's edge (#3464).
        if soft > 0.0 && effectcraft_effects::pad_within_budget(b.img.width, b.img.height, pad) < pad {
            return None;
        }
        b.pad(e, pad)?;
    }
    let (dx, dy) = (dir.sin() * dist, -dir.cos() * dist);
    let mut p = Params::default();
    p.f[0] = color;
    p.f[1] = [opacity, dx as f32, dy as f32, 0.0];
    let mut sh = e.image(b.img.width, b.img.height);
    e.pixels("shadow_make", &p, &b.img, None, &sh, None);
    if soft > 0.0 {
        sh = gaussian_blur(e, &sh, soft / 2.0, soft / 2.0, false);
    }
    if !only {
        let out = e.scratch(b.img.width, b.img.height);
        e.pixels("shadow_combine", &Params::default(), &sh, Some(&b.img), &out, None);
        sh = out;
    }
    b.img = sh;
    Some(b)
}

fn transform(e: &mut Enc, ctx: &EffectCtx, mut b: GBuf) -> Option<GBuf> {
    // Motion blur (shutter angle) renders on the CPU.
    if ctx.env.host.is_some() && effectcraft_effects::transform_shutter(ctx).is_some() {
        return None;
    }
    let opacity = ctx.params.f("opacity") as f32 / 100.0;
    // As distort::transform: After Effects' matrix, drawn outside the layer's bounds.
    if !ctx.adjustment {
        let m = effectcraft_effects::transform_matrix_px(ctx.params, |p| b.to_px(p));
        let sides = effectcraft_effects::transform_grow(&[m], b.img.width, b.img.height);
        b.pad_sides(e, sides)?;
    }
    let m = effectcraft_effects::transform_matrix_px(ctx.params, |p| b.to_px(p));
    let sampling = if ctx.params.e("sampling") == 1 { Sampling::Bicubic } else { Sampling::Bilinear };
    let empty = e.image(b.img.width, b.img.height);
    b.img = ops::warp(e, &empty, &b.img, &m, ops::WarpOptions { sampling, mode: effectcraft_color::BlendMode::Normal, opacity, seed: 0 }, None);
    Some(b)
}

// per-pixel

/// Round in the same pass that writes the effect. The normal post-step
/// quantizer recognises the result, including on a later prefix decline.
fn point_output(e: &mut Enc, mut b: GBuf, mut p: Params, data: Option<&wgpu::Buffer>, levels: Option<f32>) -> GBuf {
    p.f[4] = [levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0, 0.0];
    b.img = kernel(e, "pointwise", &p, &b.img, None, data);
    b.img.levels = levels;
    b
}

fn curves(e: &mut Enc, ctx: &EffectCtx, b: GBuf, levels: Option<f32>) -> Option<GBuf> {
    let parsed = ["rgb", "red", "green", "blue", "alpha"].map(|id| effectcraft_effects::Curve::parse_natural(ctx.params.s(id)));
    if parsed.iter().all(Option::is_none) {
        return Some(b);
    }
    let mut data = vec![];
    let mut offs = [-1.0f32; 5];
    for (i, c) in parsed.iter().enumerate() {
        let Some(c) = c else { continue };
        let (xs, ys, ms, lut) = c.tables();
        offs[i] = data.len() as f32;
        data.push(xs.len() as f32);
        data.extend_from_slice(xs);
        data.extend_from_slice(ys);
        data.extend_from_slice(ms);
        data.extend_from_slice(lut);
    }
    let buf = e.data(&data);
    let mut p = Params::default();
    p.u[0][0] = 8;
    p.f[0] = [offs[0], offs[1], offs[2], offs[3]];
    p.f[1][0] = offs[4];
    Some(point_output(e, b, p, Some(&buf), levels))
}

pub(crate) fn rgb(c: [f32; 4]) -> [f32; 4] {
    [c[0], c[1], c[2], 0.0]
}

pub(crate) fn op(code: u32) -> Params {
    let mut p = Params::default();
    p.u[0][0] = code;
    p
}

/// The same two vectors and mode feed a single effect or a resident run.
fn grade_params(id: &str, ctx: &EffectCtx) -> Option<Params> {
    let f = |k: &str| ctx.params.f(k);
    let mut p = Params::default();
    match id {
        "ec.color.tint" => {
            p.u[0][0] = 1;
            p.f[0] = rgb(ctx.params.color("black"));
            p.f[1] = rgb(ctx.params.color("white"));
            p.f[0][3] = f("amount") as f32 / 100.0;
        }
        "ec.channel.invert" => {
            // The shader does the RGB channels and Alpha; HLS / YIQ use the tone kernel.
            let ch = match ctx.params.e("channel") {
                c @ 0..=3 => c,
                effectcraft_effects::INVERT_ALPHA => 4,
                _ => return None,
            };
            p.u[0] = [6, ch, 0, 0];
            p.f[0][0] = 1.0 - f("blend") as f32 / 100.0;
        }
        "ec.generate.fill" => {
            // Both callers preflight mask coverage through catalog::gpu_supported.
            p.u[0] = [7, ctx.params.b("invert") as u32, 0, 0];
            p.f[0] = ctx.params.color("color");
            p.f[1][0] = f("opacity") as f32 / 100.0;
        }
        _ => return None,
    }
    Some(p)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GradeDecline {
    TooShort,
    Unsupported,
    Format,
    Size,
    Alpha,
    Blend,
    Color,
}

#[derive(Clone, Copy)]
struct GradeSurface {
    format: wgpu::TextureFormat,
    extent: wgpu::Extent3d,
    size: [u32; 2],
}

fn grade_candidate(step: &FxStep, expected_layer_size: Option<[f64; 2]>) -> Result<Params, GradeDecline> {
    let id = step.spec.id;
    let grade = grade_params(id, &step.ctx).ok_or(GradeDecline::Unsupported)?;
    if !effectcraft_effects::catalog::gpu_supported(id, &step.ctx) {
        return Err(GradeDecline::Unsupported);
    }
    if let Some(size) = expected_layer_size {
        // Layer bounds can differ from the scaled or padded resident texture.
        if step.ctx.layer_size != size || size.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            return Err(GradeDecline::Size);
        }
        // Fill scales premultiplied alpha. Tint and Invert mix with the input,
        // including when Invert targets alpha. Check the original f64 values.
        let valid = |key| (0.0..=100.0).contains(&step.ctx.params.f(key));
        match id {
            "ec.generate.fill" if !valid("opacity") => return Err(GradeDecline::Alpha),
            "ec.color.tint" if !valid("amount") => return Err(GradeDecline::Blend),
            "ec.channel.invert" if !valid("blend") => return Err(GradeDecline::Blend),
            _ => {}
        }
        // A finite HDR color can overflow when narrowed to the shader's f32 vectors.
        if grade.f[..2].iter().flatten().any(|v| !v.is_finite()) {
            return Err(GradeDecline::Color);
        }
    }
    Ok(grade)
}

/// Pack only the consecutive eligible prefix. A later barrier leaves an
/// already useful prefix intact for the caller to dispatch.
fn plan_grades(
    steps: &[FxStep],
    levels: Option<f32>,
    surface: Option<GradeSurface>,
    pass_batch_enabled: bool,
) -> Result<(pass_batch::Batch, Params), GradeDecline> {
    if steps.len() < 2 {
        return Err(GradeDecline::TooShort);
    }
    if let Some(GradeSurface { format, extent, size }) = surface {
        if format != crate::context::FORMAT || !matches!(levels, None | Some(255.0 | 32768.0)) {
            return Err(GradeDecline::Format);
        }
        if size.contains(&0) || size != [extent.width, extent.height] || extent.depth_or_array_layers != 1 {
            return Err(GradeDecline::Size);
        }
    }
    let expected_layer_size = surface.map(|_| steps[0].ctx.layer_size);
    let mut p = Params::default();
    let mut decline = GradeDecline::Unsupported;
    let grades = steps.iter().map(|step| {
        let grade = match grade_candidate(step, expected_layer_size) {
            Ok(grade) => grade,
            Err(reason) => {
                decline = reason;
                return None;
            }
        };
        Some((grade.u[0][0] | (grade.u[0][1] << 8), [grade.f[0], grade.f[1]]))
    });
    let batch = pass_batch::plan(pass_batch_enabled, grades, &mut p.u, &mut p.f);
    if batch.count < 2 {
        return Err(decline);
    }
    p.u[0][0] = batch.count as u32;
    p.f[10] = [levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0, 0.0];
    Ok((batch, p))
}

/// Keep intermediate results in registers, rounding at every boundary.
/// Only the opt-in path can spill grade parameters beyond the uniform block.
fn grade_chain(e: &mut Enc, steps: &[FxStep], src: &GpuImage, levels: Option<f32>) -> Option<(usize, GpuImage)> {
    static GUARDS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_GPU_FUSION_GUARDS").is_some_and(|v| v == "1"));
    let surface = (*GUARDS).then(|| GradeSurface { format: src.texture.format(), extent: src.texture.size(), size: [src.width, src.height] });
    let (batch, p) = plan_grades(steps, levels, surface, e.g.pass_batch).ok()?;
    let count = batch.count;
    if !e.g.has_kernel("grade_chain") {
        return None;
    }
    let tail = (!batch.tail.is_empty()).then(|| e.data(&batch.tail));
    let mut out = kernel(e, "grade_chain", &p, src, None, tail.as_ref());
    if e.g.pass_batch {
        use std::sync::atomic::Ordering::Relaxed;
        let t = &e.g.transfers;
        t.batch_passes.fetch_add(count as u64, Relaxed);
        let flush = match batch.flush {
            pass_batch::Flush::Hazard => &t.batch_hazards,
            pass_batch::Flush::Capacity => &t.batch_capacity,
            pass_batch::Flush::End => &t.batch_ends,
        };
        flush.fetch_add(1, Relaxed);
    }
    out.levels = levels;
    Some((count, out))
}

fn pointwise(e: &mut Enc, id: &str, ctx: &EffectCtx, b: GBuf, levels: Option<f32>) -> Option<GBuf> {
    let f = |k: &str| ctx.params.f(k);
    let mut p = Params::default();
    match id {
        "ec.color.tint" | "ec.channel.invert" | "ec.generate.fill" => p = grade_params(id, ctx)?,
        "ec.color.brightnesscontrast" => {
            let br = f("brightness") as f32 / 100.0;
            let ct = f("contrast") as f32 / 100.0;
            let k = if ct >= 0.0 { 1.0 / (1.0 - ct * 0.99) } else { 1.0 + ct };
            let legacy = ctx.params.b("useLegacy");
            // Mode: 0 = identity, 1 = legacy linear, 2 = tone curves (see `bc_modern`).
            let mode = if br == 0.0 && ct == 0.0 {
                0
            } else if legacy {
                1
            } else {
                2
            };
            p.u[0] = [2, mode, 0, 0];
            p.f[0] = [br, k, ct, 0.0];
        }
        "ec.color.huesaturation" => {
            // Colour ranges (Channel Control) render on the CPU.
            if !effectcraft_effects::huesat_ranges_identity(ctx) {
                return None;
            }
            p.u[0] = [3, ctx.params.b("colorize") as u32, 0, 0];
            p.f[0] = [f("hue") as f32 / 360.0, f("saturation") as f32 / 100.0, f("lightness") as f32 / 100.0, 0.0];
            p.f[1] = [f("colorizeHue") as f32 / 360.0, f("colorizeSaturation") as f32 / 100.0, f("colorizeLightness") as f32 / 100.0, 0.0];
        }
        "ec.color.levels" => {
            // Red / Green / Blue / Alpha controls render on the CPU.
            if !effectcraft_effects::levels_channels_identity(ctx) {
                return None;
            }
            let (clip_b, clip_w) = effectcraft_effects::levels_clip(ctx);
            p.u[0] = [4, clip_b as u32, clip_w as u32, 0];
            p.f[0] = [f("inBlack") as f32, f("inWhite") as f32, f("gamma").max(0.01) as f32, f("outBlack") as f32];
            p.f[1][0] = f("outWhite") as f32;
        }
        "ec.color.exposure" => {
            let s = effectcraft_effects::exposure_settings(ctx);
            p.u[0] = [5, ctx.params.b("bypassLinearLight") as u32, 0, 0];
            for i in 0..3 {
                p.f[0][i] = s[i].0;
                p.f[1][i] = s[i].1;
                p.f[2][i] = s[i].2;
            }
        }
        "ec.generate.gradientramp" => {
            let s = b.to_px(ctx.params.v2("start"));
            let en = b.to_px(ctx.params.v2("end"));
            let (dx, dy) = (en.0 - s.0, en.1 - s.1);
            let len2 = (dx * dx + dy * dy).max(1e-9);
            p.u[0] = [9, (ctx.params.e("shape") == 1) as u32, ctx.seed, 0];
            p.f[0] = [s.0 as f32, s.1 as f32, en.0 as f32, en.1 as f32];
            p.f[1] = rgb(ctx.params.color("startColor"));
            p.f[2] = rgb(ctx.params.color("endColor"));
            p.f[3] = [len2 as f32, f("scatter") as f32 / 512.0, f("blend") as f32 / 100.0, 0.0];
        }
        "ec.noise.fractal" => {
            // The shader covers Soft Linear noise, the Basic / Turbulent Smooth / Turbulent Basic
            // types, all Overflow modes, independent width / height scaling, Sub Influence and Sub
            // Scaling, and the None / Normal blending modes; anything else renders on the CPU.
            let pr = ctx.params;
            let kind = pr.e("fractalType");
            let mode = pr.e("blendingMode");
            let sub_offset = pr.v2("subSettings/subOffset");
            if pr.e("noiseType") != 2
                || kind > 2
                || mode > 1
                || pr.b("evolutionOptions/cycleEvolution")
                || pr.b("transform/perspectiveOffset")
                || f("subSettings/subRotation") != 0.0
                || (!pr.b("subSettings/centerSubscale") && sub_offset != [0.0, 0.0])
            {
                return None;
            }
            let octaves = f("complexity").clamp(1.0, 20.0);
            let (sr, cr) = (f("transform/rotation") as f32).to_radians().sin_cos();
            let (ox, oy) = b.to_px(pr.v2("transform/offset"));
            let s = f("transform/scale");
            let (sw, sh) = if pr.b("transform/uniformScaling") { (s, s) } else { (f("transform/scaleWidth"), f("transform/scaleHeight")) };
            let sub = effectcraft_effects::sub_scaling_ratio(f("subSettings/subScaling"));
            p.u[0] = [10, kind, octaves.ceil() as u32, f("evolutionOptions/seed") as u32 ^ 0x51ed];
            p.u[1] = [pr.b("invert") as u32, pr.e("overflow"), mode, 0];
            p.f[0] = [
                f("contrast") as f32 / 100.0,
                f("brightness") as f32 / 100.0,
                (sw * effectcraft_effects::NOISE_CELL * b.scale).max(1.0) as f32,
                (octaves - octaves.floor()) as f32,
            ];
            p.f[1] = [effectcraft_effects::noise_offset_px(ox), effectcraft_effects::noise_offset_px(oy), sr, cr];
            p.f[2] = [
                f("evolution") as f32 / 360.0,
                f("blend") as f32 / 100.0,
                (f("opacity") as f32 / 100.0).clamp(0.0, 1.0),
                (sh * effectcraft_effects::NOISE_CELL * b.scale).max(1.0) as f32,
            ];
            p.f[3] = [(f("subSettings/subInfluence") as f32 / 100.0).clamp(0.0, 1.0), 1.0 / sub as f32, effectcraft_effects::OCTAVE_SCALE_MAX, 0.0];
        }
        _ => return None,
    }
    Some(point_output(e, b, p, None, levels))
}

#[cfg(test)]
mod grade_tests {
    use super::*;
    use effectcraft_effects::Params as Values;
    use effectcraft_keyframe::Value;

    const SURFACE: GradeSurface =
        GradeSurface { format: crate::context::FORMAT, extent: wgpu::Extent3d { width: 73, height: 41, depth_or_array_layers: 1 }, size: [73, 41] };

    fn uniform_plan(steps: &[FxStep], levels: Option<f32>, surface: Option<GradeSurface>) -> Result<(usize, Params), GradeDecline> {
        plan_grades(steps, levels, surface, false).map(|(batch, params)| (batch.count, params))
    }

    #[test]
    fn guarded_batch_stops_at_invalid_tail_without_losing_the_prefix() {
        let values = Values::default();
        let mut bad = Values::default();
        bad.values.insert("amount".into(), Value::Scalar(-1.0));
        let steps: [_; 8] = std::array::from_fn(|i| step("ec.color.tint", if i == 6 { &bad } else { &values }));
        let (batch, packed) = plan_grades(&steps, Some(255.0), Some(SURFACE), true).unwrap();
        assert_eq!(batch.flush, pass_batch::Flush::Hazard);
        assert_eq!(batch.count, 6);
        assert_eq!(packed.u[0][0] as usize, batch.count);
        assert_eq!(batch.tail.len(), 8);
        assert_eq!(plan_grades(&steps, Some(255.0), None, true).unwrap().0.count, steps.len());
    }

    fn step<'a>(id: &str, params: &'a Values) -> FxStep<'a> {
        let ctx = EffectCtx { params, time: 0.0, layer_size: [146.0, 82.0], seed: 0, adjustment: false, env: Default::default() };
        FxStep { spec: effectcraft_effects::find(id).unwrap(), ctx }
    }

    #[test]
    fn grades_require_matching_surface_and_supported_depth() {
        let values = Values::default();
        let mut pair = [step("ec.color.tint", &values), step("ec.channel.invert", &values)];
        let plan = |surface, levels| uniform_plan(&pair, levels, Some(surface)).map(|(count, _)| count);
        for levels in [None, Some(255.0), Some(32768.0)] {
            assert_eq!(plan(SURFACE, levels), Ok(pair.len()));
        }
        assert_eq!(plan(SURFACE, Some(f32::NAN)), Err(GradeDecline::Format));
        assert_eq!(plan(GradeSurface { format: wgpu::TextureFormat::Rgba16Float, ..SURFACE }, None), Err(GradeDecline::Format));
        assert_eq!(plan(GradeSurface { size: [41, 73], ..SURFACE }, None), Err(GradeDecline::Size));
        pair[1].ctx.layer_size[1] += 1.0;
        assert_eq!(uniform_plan(&pair, None, Some(SURFACE)).unwrap_err(), GradeDecline::Size);
    }

    #[test]
    fn grade_guards_reject_invalid_alpha_and_blend_only_on_opt_in() {
        let values = Values::default();
        for (id, key, value, reason) in [
            ("ec.generate.fill", "opacity", f64::NAN, GradeDecline::Alpha),
            ("ec.channel.invert", "blend", -1.0, GradeDecline::Blend),
            ("ec.color.tint", "amount", 100.000001, GradeDecline::Blend),
        ] {
            let mut bad = Values::default();
            bad.values.insert(key.into(), Value::Scalar(value));
            let pair = [step("ec.color.tint", &values), step(id, &bad)];
            assert_eq!(uniform_plan(&pair, None, Some(SURFACE)).unwrap_err(), reason);
            assert!(uniform_plan(&pair, None, None).is_ok());
        }
    }

    #[test]
    fn grade_guards_stop_before_nonfinite_packed_colors() {
        let values = Values::default();
        let tint = || step("ec.color.tint", &values);
        for (id, key, component) in
            [("ec.color.tint", "black", f64::NAN), ("ec.color.tint", "white", f64::MAX), ("ec.generate.fill", "color", f64::NEG_INFINITY)]
        {
            let mut bad = Values::default();
            bad.values.insert(key.into(), Value::Color([0.0, 0.0, component, 1.0]));
            let steps = [tint(), tint(), step(id, &bad), tint()];
            let (count, packed) = uniform_plan(&steps, None, Some(SURFACE)).unwrap();
            assert_eq!(count, 2);
            assert_eq!(packed.u[0][0] as usize, count);
            assert_eq!(uniform_plan(&steps[1..], None, Some(SURFACE)).unwrap_err(), GradeDecline::Color);
            assert_eq!(uniform_plan(&steps, None, None).unwrap().0, steps.len());
        }
    }

    #[test]
    fn grades_keep_partial_alpha_blend_and_stop_at_first_barrier() {
        let mut values = Values::default();
        values.values.insert("channel".into(), Value::Enum(effectcraft_effects::INVERT_ALPHA));
        values.values.insert("blend".into(), Value::Scalar(37.0));
        let tint = || step("ec.color.tint", &values);
        let steps = [tint(), step("ec.channel.invert", &values), step("ec.blur.gaussian", &values), tint()];
        let (count, _) = uniform_plan(&steps, None, Some(SURFACE)).unwrap();
        assert_eq!(steps[count].spec.id, "ec.blur.gaussian");
        assert_eq!(uniform_plan(&steps[1..], None, Some(SURFACE)).unwrap_err(), GradeDecline::Unsupported);
        assert_eq!(uniform_plan(&steps[..1], None, Some(SURFACE)).unwrap_err(), GradeDecline::TooShort);
    }
}
