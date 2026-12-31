//! Compositing primitives: each mirrors a CPU operation in `effectcraft-raster` /
//! `effectcraft-render` and returns a new image (GPU images are immutable).

use effectcraft_color::{BlendMode, Conversion};
use effectcraft_geom::{Mat3, Rect};
use effectcraft_project::{HdrMode, MatteKind};
use effectcraft_raster::Sampling;

use crate::context::{Enc, GpuImage, Params};

mod shutter;
pub(crate) use shutter::{Isolation, blend as blend_shutter};

/// Index of a blend mode in `BlendMode::ALL` (the kernels' mode numbers).
pub fn mode_id(m: BlendMode) -> u32 {
    BlendMode::ALL.iter().position(|x| *x == m).unwrap_or(0) as u32
}

fn sampling_id(s: Sampling) -> u32 {
    match s {
        Sampling::Nearest => 0,
        Sampling::Bilinear => 1,
        Sampling::Bicubic => 2,
    }
}

fn rows(m: &Mat3) -> [[f32; 4]; 3] {
    m.0.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0])
}

/// Box-filter halving (minification pre-filter).
pub fn half(e: &mut Enc, src: &GpuImage) -> GpuImage {
    let out = e.scratch(src.width.div_ceil(2).max(1), src.height.div_ceil(2).max(1));
    e.pixels("half", &Params::default(), src, None, &out, None);
    out
}

/// Sampling and blending policy for a transformed GPU image.
pub struct WarpOptions {
    pub sampling: Sampling,
    pub mode: BlendMode,
    pub opacity: f32,
    pub seed: u32,
}

/// Draw `src` transformed by `m` onto `dst`, or accumulate it with a sample weight.
pub fn warp(e: &mut Enc, dst: &GpuImage, src: &GpuImage, m: &Mat3, opts: WarpOptions, accumulate: Option<f32>) -> GpuImage {
    warp_q(e, dst, src, m, opts, accumulate, None)
}

/// [`warp`], clamping and quantising the result to `levels` (8/16 bpc: the comp after a layer,
/// in the same pass).
pub fn warp_q(e: &mut Enc, dst: &GpuImage, src: &GpuImage, m: &Mat3, opts: WarpOptions, accumulate: Option<f32>, levels: Option<f32>) -> GpuImage {
    // A stencil that lands on no pixel (empty source, singular transform, footprint off the
    // canvas) covers nothing, so nothing below it shows through: clear, as the CPU warp does.
    let stencil_miss = accumulate.is_none() && opts.opacity > 0.0 && matches!(opts.mode, BlendMode::StencilAlpha | BlendMode::StencilLuma);
    warp_into(e, dst, (src, &mut Vec::new()), m, opts, accumulate, levels)
        .unwrap_or_else(|| if stencil_miss { e.zeros(dst.width, dst.height) } else { dst.clone() })
}

/// Accumulate a shutter's transforms, sharing reduced images only within this placement.
pub(crate) fn accumulate_warps(e: &mut Enc, mut acc: GpuImage, src: &GpuImage, matrices: &[Mat3], sampling: Sampling) -> GpuImage {
    let mut reduced = Vec::new();
    let weight = 1.0 / matrices.len() as f32;
    let size = (acc.width, acc.height);
    let plans = matrices.iter().filter_map(|m| {
        let opts = WarpOptions { sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        warp_plan(size, (src.width, src.height), m, opts, Some(weight), None)
    });
    for plan in shutter_runs(plans) {
        let img = plan.prefilter(e, src, &mut reduced);
        acc = plan.draw(e, &acc, img, size, None);
    }
    acc
}

/// One source and one accumulator, before applying a crop origin. Compare
/// the exact device input, including signed zeros, clipped bounds and mip.
/// Misses already omitted by warp_plan still count in the original weight.
fn shutter_runs(plans: impl Iterator<Item = WarpPlan>) -> impl Iterator<Item = WarpPlan> {
    let mut plans = plans.peekable();
    std::iter::from_fn(move || {
        let mut plan = plans.next()?;
        let mut extra = 0;
        if plan.params.u[0][3] & 1 != 0 {
            while extra + 1 < effectcraft_render::MAX_ADAPTIVE_SAMPLES
                && plans
                    .next_if(|p| p.depth == plan.depth && p.params.u == plan.params.u && bytemuck::bytes_of(&p.params.f) == bytemuck::bytes_of(&plan.params.f))
                    .is_some()
            {
                extra += 1;
            }
        }
        plan.params.u[1][2] = extra;
        Some(plan)
    })
}

fn warp_into(
    e: &mut Enc,
    dst: &GpuImage,
    (src, reduced): (&GpuImage, &mut Vec<GpuImage>),
    m: &Mat3,
    opts: WarpOptions,
    accumulate: Option<f32>,
    levels: Option<f32>,
) -> Option<GpuImage> {
    let plan = warp_plan((dst.width, dst.height), (src.width, src.height), m, opts, accumulate, levels)?;
    let img = plan.prefilter(e, src, reduced);
    Some(plan.draw(e, dst, img, (dst.width, dst.height), levels))
}

/// One pose on a disposable canvas. Use the ordinary warp's clipped
/// bounds, inverse rows and mip level even for a partial dispatch.
pub(crate) fn warp_canvas(e: &mut Enc, dst: &mut GpuImage, src: &GpuImage, m: &Mat3, opts: WarpOptions, levels: Option<f32>) -> GpuImage {
    let mode = opts.mode;
    if !matches!(mode, BlendMode::Normal | BlendMode::Screen) {
        return warp_q(e, dst, src, m, opts, None, levels);
    }
    let size = (dst.width, dst.height);
    let Some(mut plan) = warp_plan(size, (src.width, src.height), m, opts, None, levels) else { return dst.clone() };
    let mut reduced = Vec::new();
    let img = plan.prefilter(e, src, &mut reduced);
    let [x, y, right, bottom] = plan.params.f[4].map(|v| v as u32);
    if dst.width.max(dst.height) <= 1 << 23 && x < right && y < bottom && right <= dst.width && bottom <= dst.height {
        // Round to the workgroup grid to reuse scratch sizes across poses.
        let origin = [x / 16 * 16, y / 16 * 16];
        let extent = (right.next_multiple_of(16).min(dst.width) - origin[0], bottom.next_multiple_of(16).min(dst.height) - origin[1]);
        if can_patch(e, dst, origin, extent, mode, levels) {
            plan.params.u[1][..2].copy_from_slice(&origin);
            plan.params.u[2][..2].copy_from_slice(&origin);
            let patch = plan.draw(e, dst, img, extent, levels);
            e.copy_into(&patch, dst, origin[0], origin[1]);
            return dst.clone();
        }
    }
    plan.draw(e, dst, img, size, levels)
}

/// The shader's exact footprint and inputs, shared by full and tiled dispatch.
pub(crate) struct WarpPlan {
    pub params: Params,
    pub depth: usize,
}

impl WarpPlan {
    fn draw(&self, e: &mut Enc, dst: &GpuImage, img: &GpuImage, (w, h): (u32, u32), levels: Option<f32>) -> GpuImage {
        let mut out = e.scratch(w, h);
        e.pixels("warp_blend", &self.params, img, Some(dst), &out, None);
        out.levels = levels;
        out
    }

    pub fn prefilter<'a>(&self, e: &mut Enc, src: &'a GpuImage, reduced: &'a mut Vec<GpuImage>) -> &'a GpuImage {
        while reduced.len() < self.depth {
            reduced.push(half(e, reduced.last().unwrap_or(src)));
        }
        if self.depth == 0 { src } else { &reduced[self.depth - 1] }
    }
}

pub(crate) fn warp_plan(dst: (u32, u32), src: (u32, u32), m: &Mat3, opts: WarpOptions, accumulate: Option<f32>, levels: Option<f32>) -> Option<WarpPlan> {
    let WarpOptions { sampling, mode, opacity, seed } = opts;
    if src.0 == 0 || src.1 == 0 || opacity <= 0.0 {
        return None;
    }
    let mut inv = m.inverse()?;
    let bounds = m.map_rect(&Rect::from_size(src.0 as f64, src.1 as f64)).inflate(1.0).round_out();
    let area = bounds.intersect(&Rect::from_size(dst.0 as f64, dst.1 as f64));
    if area.is_empty() {
        return None;
    }
    let depth = effectcraft_raster::warp::warp_level(m, &mut inv, src.0, src.1);
    let (x0, x1) = (area.x0.max(0.0) as u32, area.x1.min(dst.0 as f64) as u32);
    let (y0, y1) = (area.y0.max(0.0) as u32, area.y1.min(dst.1 as f64) as u32);
    let mut p = Params::default();
    let clear = matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma);
    let flags = u32::from(accumulate.is_some()) | if clear && accumulate.is_none() { 2 } else { 0 };
    p.u[0] = [mode_id(mode), sampling_id(sampling), seed, flags];
    let r = rows(&inv);
    p.f[0] = r[0];
    p.f[1] = r[1];
    p.f[2] = r[2];
    p.f[3] = [opacity, accumulate.unwrap_or(1.0), levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v)];
    p.f[4] = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
    Some(WarpPlan { params: p, depth })
}

/// `Image::blend_from`: blend `src` (same size) onto `dst`, clamping and quantising the result
/// to `levels` when set (see [`warp_q`]).
pub fn blend_full(e: &mut Enc, dst: &GpuImage, src: &GpuImage, mode: BlendMode, opacity: f32, seed: u32, levels: Option<f32>) -> GpuImage {
    blend_at(e, dst, (src, [0, 0]), mode, opacity, seed, levels)
}

fn blend_at(e: &mut Enc, dst: &GpuImage, (src, origin): (&GpuImage, [u32; 2]), mode: BlendMode, opacity: f32, seed: u32, levels: Option<f32>) -> GpuImage {
    blend_region(e, dst, (src, origin), mode, opacity, seed, (levels, false))
}

fn can_patch(e: &Enc, dst: &mut GpuImage, [x, y]: [u32; 2], (w, h): (u32, u32), mode: BlendMode, levels: Option<f32>) -> bool {
    matches!(mode, BlendMode::Normal | BlendMode::Screen)
        && dst.levels == levels
        && u64::from(w) * u64::from(h) * 8 < u64::from(dst.width) * u64::from(dst.height)
        && x.checked_add(w).is_some_and(|end| end <= dst.width)
        && y.checked_add(h).is_some_and(|end| end <= dst.height)
        && e.private_canvas(dst)
}

/// When the backdrop is private and its exterior already has the
/// requested precision, only the cropped result needs a new texture.
/// Finish the compute pass before copying it back into the backdrop.
fn blend_local(
    e: &mut Enc,
    dst: &mut GpuImage,
    (src, origin): (&GpuImage, [u32; 2]),
    mode: BlendMode,
    opacity: f32,
    seed: u32,
    levels: Option<f32>,
) -> GpuImage {
    if can_patch(e, dst, origin, (src.width, src.height), mode, levels) {
        let patch = blend_region(e, dst, (src, origin), mode, opacity, seed, (levels, true));
        e.copy_into(&patch, dst, origin[0], origin[1]);
        return dst.clone();
    }
    blend_at(e, dst, (src, origin), mode, opacity, seed, levels)
}

fn blend_region(
    e: &mut Enc,
    dst: &GpuImage,
    (src, origin): (&GpuImage, [u32; 2]),
    mode: BlendMode,
    opacity: f32,
    seed: u32,
    (levels, local): (Option<f32>, bool),
) -> GpuImage {
    let mut p = Params::default();
    p.u[0] = [mode_id(mode), 0, seed, 0];
    if local {
        p.u[2][..2].copy_from_slice(&origin);
    } else if (src.width, src.height) != (dst.width, dst.height) {
        p.u[1] = [origin[0], origin[1], src.width, src.height];
    }
    p.f[0] = [opacity, levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0];
    let extent = if local { src } else { dst };
    let mut out = e.scratch(extent.width, extent.height);
    e.pixels("blend_full", &p, src, Some(dst), &out, None);
    out.levels = levels;
    out
}

#[cfg(test)]
thread_local! {
    pub(crate) static MATTE_PIXELS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Multiply an isolated layer by its track matte.
pub fn matte(e: &mut Enc, iso: &GpuImage, matte: &GpuImage, kind: MatteKind) -> GpuImage {
    let mut p = Params::default();
    p.u[0][0] = match kind {
        MatteKind::Alpha => 0,
        MatteKind::AlphaInverted => 1,
        MatteKind::Luma => 2,
        MatteKind::LumaInverted => 3,
    };
    let out = e.scratch(iso.width, iso.height);
    #[cfg(test)]
    MATTE_PIXELS.with(|count| count.set(count.get() + u64::from(out.width) * u64::from(out.height)));
    e.pixels("matte", &p, iso, Some(matte), &out, None);
    out
}

/// Preserve Transparency: multiply by the alpha below.
pub fn preserve(e: &mut Enc, iso: &GpuImage, canvas: &GpuImage) -> GpuImage {
    let out = e.scratch(iso.width, iso.height);
    e.pixels("preserve", &Params::default(), iso, Some(canvas), &out, None);
    out
}

/// Knockout: clear what lies below the layer's content.
pub fn knockout(e: &mut Enc, canvas: &GpuImage, shape: &GpuImage) -> GpuImage {
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("knockout", &Params::default(), canvas, Some(shape), &out, None);
    out
}

/// `styles::blend_beside_body`: the placed body and outside-Stroke ring shares, each blended
/// against `backdrop` in its own mode and combined where they share a pixel.
pub fn blend_beside(e: &mut Enc, backdrop: &GpuImage, body: &GpuImage, ring: &GpuImage, body_mode: BlendMode, ring_mode: BlendMode, seed: u32) -> GpuImage {
    let (rows, stride) = e.image_rows(backdrop);
    let mut p = Params::default();
    p.u[0] = [mode_id(body_mode), mode_id(ring_mode), seed, stride];
    let out = e.scratch(backdrop.width, backdrop.height);
    e.pixels("blend_beside", &p, body, Some(ring), &out, Some(&rows));
    out
}

/// Styled-layer finish: move `canvas` toward `tmp` by `opacity` on the enabled channels.
pub fn channel_mix(e: &mut Enc, canvas: &GpuImage, tmp: &GpuImage, channels: [bool; 3], opacity: f32) -> GpuImage {
    let mut p = Params::default();
    p.u[0] = [channels[0] as u32, channels[1] as u32, channels[2] as u32, 0];
    p.f[0][0] = opacity;
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("channel_mix", &p, canvas, Some(tmp), &out, None);
    out
}

/// Compose support in output pixels. For a running box sum, a radius
/// alone is insufficient: resetting the accumulator at the crop edge
/// changes rounding. Preserve its original start along every such axis.
fn adjustment_input(
    ctx: &effectcraft_render::EvalCtx,
    layer: &effectcraft_project::Layer,
    scale: f64,
    dst: (u32, u32),
    [left, top, right, bottom]: [u32; 4],
) -> Option<[u32; 4]> {
    let mut halo = [0u32; 2];
    let mut prefix = [false; 2];
    if let Some(effects) = layer.effects().filter(|_| layer.switches.effects) {
        for group in effects.groups().filter(|g| g.enabled) {
            let effectcraft_project::GroupKind::Effect { effect } = &group.kind else { return None };
            if effectcraft_render::cache::pointwise_effect(effect) {
                continue;
            }
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox") {
                return None;
            }
            let params = effectcraft_effects::flatten_params(group, &mut |p| ctx.value(layer, p));
            let reach = effectcraft_effects::blur_reach_xy(effect, &params, scale)?;
            let sampled = effect == "ec.blur.gaussian" && {
                let sigma = params.f("blurriness").max(0.0) * 0.5 * scale;
                effectcraft_raster::gaussian_is_exact(sigma, sigma)
            };
            for axis in 0..2 {
                halo[axis] = halo[axis].checked_add(reach[axis])?;
                prefix[axis] |= !sampled && reach[axis] != 0;
            }
        }
    }
    Some([
        if prefix[0] { 0 } else { left.saturating_sub(halo[0]) },
        if prefix[1] { 0 } else { top.saturating_sub(halo[1]) },
        right.saturating_add(halo[0]).min(dst.0),
        bottom.saturating_add(halo[1]).min(dst.1),
    ])
}

/// A white, unmasked adjustment solid translated over a local stack.
/// The same inverse rows and inflated bounds drive the ordinary matte warp.
pub(crate) struct AdjustmentPatch {
    origin: [u32; 2],
    pub size: (u32, u32),
    params: Params,
}

impl AdjustmentPatch {
    pub fn new(
        r: &effectcraft_render::Renderer,
        ctx: &effectcraft_render::EvalCtx,
        layer: &effectcraft_project::Layer,
        dst: (u32, u32),
        opacity: f32,
    ) -> Option<Self> {
        let levels = r.pipe().levels?;
        let (pl, src) = r.white_adjustment_placement(ctx, layer)?;
        let [m] = pl.matrices.as_slice() else { return None };
        let [[a, b, x], [c, d, y], bottom] = m.0;
        if pl.sampling != Sampling::Bilinear
            || [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
            || bottom != [0.0, 0.0, 1.0]
            || !x.is_finite()
            || !y.is_finite()
            || !opacity.is_finite()
            || dst.0.max(dst.1).max(src.0).max(src.1) > 1 << 23
        {
            return None;
        }
        let opts = WarpOptions { sampling: pl.sampling, mode: BlendMode::Normal, opacity: 1.0, seed: pl.seed };
        let plan = warp_plan(dst, src, m, opts, None, None)?;
        let [left, top, right, bottom] = plan.params.f[4].map(|v| v as u32);
        if plan.depth != 0 || left >= right || top >= bottom || right > dst.0 || bottom > dst.1 {
            return None;
        }
        let [left, top, right, bottom] = adjustment_input(ctx, layer, r.opts.scale, dst, [left, top, right, bottom])?;
        let size = (right - left, bottom - top);
        // Budget for a crop copy and a possible second copy into the private canvas.
        if 4 * u64::from(size.0) * u64::from(size.1) >= u64::from(dst.0) * u64::from(dst.1) {
            return None;
        }
        let mut params = Params::default();
        params.u[0] = [0, src.0, src.1, 0];
        params.u[1] = [left, top, 0, 0];
        params.f[0] = [opacity, levels, 1.0 / levels, 0.0];
        params.f[1] = [plan.params.f[0][2], plan.params.f[1][2], 0.0, 0.0];
        Some(Self { origin: [left, top], size, params })
    }

    pub fn input(&self, e: &mut Enc, canvas: &GpuImage) -> GpuImage {
        let [x, y] = self.origin;
        e.crop(canvas, i64::from(x), i64::from(y), self.size.0, self.size.1)
    }

    pub fn mix(mut self, e: &mut Enc, canvas: &mut GpuImage, adjusted: &GpuImage) {
        let levels = Some(self.params.f[0][1]);
        let patch = canvas.levels == levels && e.private_canvas(canvas);
        let (w, h) = if patch {
            self.params.u[1][2..].copy_from_slice(&self.origin);
            self.size
        } else {
            (canvas.width, canvas.height)
        };
        let mut out = e.scratch(w, h);
        e.pixels("adjust_mix", &self.params, canvas, Some(adjusted), &out, None);
        if patch {
            e.copy_into(&out, canvas, self.origin[0], self.origin[1]);
        } else {
            out.levels = levels;
            *canvas = out;
        }
        log::trace!(target: "effectcraft_gpu", "adjustment input={:?} output={w}x{h} private={patch}", self.size);
    }
}

/// Adjustment layer finish: move `canvas` toward `adjusted` by `matte`'s alpha × `opacity`.
pub fn adjust_mix(e: &mut Enc, canvas: &GpuImage, adjusted: &GpuImage, matte: &GpuImage, opacity: f32) -> GpuImage {
    let (rows, stride) = e.image_rows(matte);
    let mut p = Params::default();
    p.u[0][0] = stride;
    p.f[0][0] = opacity;
    let out = e.scratch(canvas.width, canvas.height);
    e.pixels("adjust_mix", &p, canvas, Some(adjusted), &out, Some(&rows));
    out
}

/// Clamp and quantise to `levels` steps (8/16 bpc).
pub fn quantize(e: &mut Enc, img: &GpuImage, levels: f32) -> GpuImage {
    // Quantising is idempotent: an image a fused kernel already quantised stays as it is.
    if img.levels == Some(levels) {
        return img.clone();
    }
    let mut p = Params::default();
    p.f[0][0] = levels;
    p.f[0][1] = 1.0 / levels;
    let mut out = e.scratch(img.width, img.height);
    e.pixels("quantize", &p, img, None, &out, None);
    out.levels = Some(levels);
    out
}

pub(crate) fn curve_id(s: Option<effectcraft_color::ColorSpace>) -> u32 {
    use effectcraft_color::space::Curve;
    match s.map(|s| s.curve()) {
        None | Some(Curve::Linear) => 0,
        Some(Curve::Srgb) => 1,
        Some(Curve::Gamma24) => 2,
        Some(Curve::Pq) => 3,
        Some(Curve::Hlg) => 4,
    }
}

/// Colour conversion on straight colour (`render::color::convert`).
pub fn convert(e: &mut Enc, img: &GpuImage, c: &Conversion) -> GpuImage {
    convert_with(e, img, c, HdrMode::Clip)
}

/// `render::color::output_hdr` in one pass: to linear output primaries, the HDR curve, then the
/// output's encoding. `None` when the two conversions don't meet in linear light (the CPU then
/// draws the step).
pub fn output_hdr(e: &mut Enc, img: &GpuImage, to_linear: Option<Conversion>, mode: HdrMode, encode: Conversion) -> Option<GpuImage> {
    if encode.decode.is_some() || encode.hlg_ootf.is_some() || encode.matrix.is_some() {
        return None;
    }
    let joined = match to_linear {
        Some(c) if c.encode.is_some() => return None,
        Some(c) => Conversion { encode: encode.encode, ..c },
        None => encode,
    };
    Some(convert_with(e, img, &joined, mode))
}

fn convert_with(e: &mut Enc, img: &GpuImage, c: &Conversion, hdr: HdrMode) -> GpuImage {
    let mut p = Params::default();
    p.u[1][0] = match hdr {
        HdrMode::Clip => 0,
        HdrMode::Compand => 1,
        HdrMode::ToneMap => 2,
    };
    p.u[0] = [curve_id(c.decode), c.matrix.is_some() as u32, curve_id(c.encode), c.hlg_ootf.is_some() as u32];
    if let Some(m) = c.matrix {
        for i in 0..3 {
            p.f[i] = [m[i][0], m[i][1], m[i][2], 0.0];
        }
    }
    if let Some(ootf) = &c.hlg_ootf {
        let [r, g, b] = ootf.weights();
        p.f[3] = [r, g, b, ootf.exponent()];
    }
    let out = e.scratch(img.width, img.height);
    e.pixels("convert", &p, img, None, &out, None);
    out
}
