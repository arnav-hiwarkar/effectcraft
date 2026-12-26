//! Compositing primitives: each mirrors a CPU operation in `effectcraft-raster` /
//! `effectcraft-render`. Shared inputs remain immutable during bounded canvas updates.

use effectcraft_color::{BlendMode, Conversion};
use effectcraft_geom::{Mat3, Rect};
use effectcraft_project::MatteKind;
use effectcraft_raster::Sampling;

use crate::context::{Enc, GpuImage, Params};

mod shutter;
pub(crate) use shutter::{Isolation, isolate, shutter_sum};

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
    for m in matrices {
        let opts = WarpOptions { sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        if let Some(next) = warp_into(e, &acc, (src, &mut reduced), m, opts, Some(weight), None) {
            acc = next;
        }
    }
    acc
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
    let mut out = e.scratch(dst.width, dst.height);
    e.pixels("warp_blend", &plan.params, img, Some(dst), &out, None);
    out.levels = levels;
    Some(out)
}

/// The shader's exact footprint and inputs, shared by full and tiled dispatch.
pub(crate) struct WarpPlan {
    pub params: Params,
    pub depth: usize,
}

impl WarpPlan {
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

fn blend_params(mode: BlendMode, opacity: f32, seed: u32, levels: Option<f32>) -> Params {
    let mut p = Params::default();
    p.u[0] = [mode_id(mode), 0, seed, 0];
    p.f[0] = [opacity, levels.unwrap_or(0.0), levels.map_or(0.0, |v| 1.0 / v), 0.0];
    p
}

pub(crate) fn blend_at(
    e: &mut Enc,
    dst: &GpuImage,
    (src, origin): (&GpuImage, [u32; 2]),
    mode: BlendMode,
    opacity: f32,
    seed: u32,
    levels: Option<f32>,
) -> GpuImage {
    let mut p = blend_params(mode, opacity, seed, levels);
    if (src.width, src.height) != (dst.width, dst.height) {
        p.u[1] = [origin[0], origin[1], src.width, src.height];
    }
    let mut out = e.scratch(dst.width, dst.height);
    e.pixels("blend_full", &p, src, Some(dst), &out, None);
    out.levels = levels;
    out
}

/// A transparent miss leaves the backdrop untouched for non-stencil modes.
/// Noise and backdrop samples still use absolute canvas coordinates.
pub(crate) fn blend_window(e: &mut Enc, canvas: &mut GpuImage, src: &Window, mode: BlendMode, opacity: f32, seed: u32, levels: Option<f32>) {
    if mode.is_stencil() || !patchable(e, canvas, src, levels) {
        *canvas = blend_at(e, canvas, (&src.img, src.origin), mode, opacity, seed, levels);
        return;
    }
    let mut p = blend_params(mode, opacity, seed, levels);
    p.u[2][..2].copy_from_slice(&src.origin);
    let patch = e.scratch(src.img.width, src.img.height);
    e.pixels("blend_full", &p, &src.img, Some(canvas), &patch, None);
    e.copy_into(&patch, canvas, src.origin[0], src.origin[1]);
    canvas.levels = levels;
}

/// A canvas-aligned texture with transparent black everywhere outside.
pub(crate) struct Window {
    pub img: GpuImage,
    pub origin: [u32; 2],
}

impl Window {
    pub fn full(img: GpuImage) -> Self {
        Self { img, origin: [0, 0] }
    }

    fn bounds(&self) -> [u32; 4] {
        [self.origin[0], self.origin[1], self.img.width, self.img.height]
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static MATTE_PIXELS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Multiply two inputs in the same local frame.
pub fn matte(e: &mut Enc, iso: &GpuImage, matte: &GpuImage, kind: MatteKind) -> GpuImage {
    matte_windows(e, &Window::full(iso.clone()), &Window::full(matte.clone()), kind).img
}

/// Keep the union, even for inverted mattes. This also computes zero times
/// a nonfinite matte outside the source, just as the dense kernel would.
pub(crate) fn matte_windows(e: &mut Enc, iso: &Window, matte: &Window, kind: MatteKind) -> Window {
    let mut p = Params::default();
    p.u[0][0] = match kind {
        MatteKind::Alpha => 0,
        MatteKind::AlphaInverted => 1,
        MatteKind::Luma => 2,
        MatteKind::LumaInverted => 3,
    };
    let [x, y, w, h] = iso.bounds();
    let [mx, my, mw, mh] = matte.bounds();
    let origin = [x.min(mx), y.min(my)];
    let img = e.scratch((x + w).max(mx + mw) - origin[0], (y + h).max(my + mh) - origin[1]);
    p.u[1] = [x - origin[0], y - origin[1], w, h];
    p.u[2] = [mx - origin[0], my - origin[1], mw, mh];
    #[cfg(test)]
    MATTE_PIXELS.with(|count| count.set(count.get() + u64::from(img.width) * u64::from(img.height)));
    e.pixels("matte", &p, &iso.img, Some(&matte.img), &img, None);
    Window { img, origin }
}

/// Preserve Transparency: multiply by the alpha below.
pub fn preserve(e: &mut Enc, iso: &GpuImage, canvas: &GpuImage) -> GpuImage {
    preserve_window(e, &Window::full(iso.clone()), canvas)
}

pub(crate) fn preserve_window(e: &mut Enc, iso: &Window, canvas: &GpuImage) -> GpuImage {
    let out = e.scratch(canvas.width, canvas.height);
    let mut p = Params::default();
    p.u[1] = iso.bounds();
    e.pixels("preserve", &p, &iso.img, Some(canvas), &out, None);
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

/// A sparse finish reads the old canvas, writes a separate small image,
/// then copies that image back in command order. The exterior must already
/// have the requested depth. Leave larger rectangles to the single pass.
fn patchable(e: &Enc, canvas: &mut GpuImage, window: &Window, levels: Option<f32>) -> bool {
    let [x, y, w, h] = window.bounds();
    let area = u64::from(w) * u64::from(h);
    w > 0
        && h > 0
        && x.checked_add(w).is_some_and(|end| end <= canvas.width)
        && y.checked_add(h).is_some_and(|end| end <= canvas.height)
        && area < u64::from(canvas.width) * u64::from(canvas.height) / 4
        && (levels.is_none() || canvas.levels == levels)
        && e.private_canvas(canvas)
}

/// Adjustment layer finish: move the backdrop toward the adjusted comp.
/// Only a 2D layer ending at a depth boundary may round the patch early.
pub(crate) fn adjust_mix(e: &mut Enc, canvas: &mut GpuImage, adjusted: &Window, matte: &Window, opacity: f32, levels: Option<f32>) {
    let local = patchable(e, canvas, matte, levels);
    let (rows, stride) = e.image_rows(&matte.img);
    let mut p = Params::default();
    p.u[0][0] = stride;
    p.u[1] = matte.bounds();
    p.u[2] = adjusted.bounds();
    p.f[0][0] = opacity;
    let out = if local {
        p.u[3][..2].copy_from_slice(&matte.origin);
        e.scratch(matte.img.width, matte.img.height)
    } else {
        e.scratch(canvas.width, canvas.height)
    };
    e.pixels("adjust_mix", &p, canvas, Some(&adjusted.img), &out, Some(&rows));
    if local {
        // Keep the original f32 store before rounding. Fusing the two
        // arithmetic expressions could move a value across a rounding tie.
        let patch = if let Some(l) = levels { quantize(e, &out, l) } else { out };
        let [x, y] = matte.origin;
        e.copy_into(&patch, canvas, x, y);
        canvas.levels = levels;
    } else {
        *canvas = out;
    }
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
    let mut p = Params::default();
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
