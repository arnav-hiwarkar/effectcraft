//! Projective warps composited straight into a destination (the layer transform step).

mod window;

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use effectcraft_color::{BlendMode, blend_pixel};
use effectcraft_geom::{Mat3, Rect, Vec2, vec2};
use rayon::prelude::*;

use crate::over::{BLOCK, Bytes, Dot, faded, is_clear, over_bytes, over_row};
use crate::{Image, Pack, Px, hash_noise};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    #[default]
    Bilinear,
    Bicubic,
}

#[derive(Clone, Copy, Debug)]
pub struct WarpOpts {
    pub sampling: Sampling,
    pub opacity: f32,
    pub mode: BlendMode,
    pub seed: u32,
    /// Only touch destination pixels inside this rect (dst pixel coords).
    pub clip: Option<Rect>,
}

impl Default for WarpOpts {
    fn default() -> Self {
        WarpOpts { sampling: Sampling::Bilinear, opacity: 1.0, mode: BlendMode::Normal, seed: 0, clip: None }
    }
}

#[cfg(test)]
thread_local! {
    static HALF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HALF_PIXELS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Box-filter halving (for minification).
fn half(src: &Image) -> Image {
    half_region(src, 0, 0, src.width.div_ceil(2).max(1), src.height.div_ceil(2).max(1))
}

fn half_region(src: &Image, left: u32, top: u32, w: u32, h: u32) -> Image {
    #[cfg(test)]
    {
        HALF_CALLS.set(HALF_CALLS.get() + 1);
        HALF_PIXELS.set(HALF_PIXELS.get() + u64::from(w) * u64::from(h));
    }
    let mut out = Image::new(w, h);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (sx, sy) = (2 * (i64::from(left) + x as i64), 2 * (i64::from(top) + y as i64));
            let mut acc = [0.0f32; 4];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = src.get_clamped(sx + dx, sy + dy);
                for c in 0..4 {
                    acc[c] += p[c];
                }
            }
            *px = acc.map(|v| v * 0.25);
        }
    });
    out
}

/// Draw `src` transformed by `m` (src pixel space → dst pixel space) onto `dst` with blending.
///
/// Affine transforms with non-stencil modes take a fast path (per-row span clipping, interior
/// bilinear without bounds checks, integer-translation copies, inlined Normal blending); it
/// matches [`composite_warp_reference`] to float rounding.
pub fn composite_warp(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts) {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, true, None, None);
}

/// [`composite_warp`], also returning the destination pixels it changed when it knows them:
/// `Some([x0, y0, x1, y1])` (half-open, empty when nothing was drawn) on the fast affine path,
/// `None` otherwise. With `quantize` (an 8/16 bpc destination's levels), the fast path also
/// quantises each pixel it blends ([`crate::quantize_px`]): exactly when this returns `Some`.
pub fn composite_warp_changed(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts, quantize: Option<f32>) -> Option<[u32; 4]> {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, true, None, quantize)
}

/// `dst += warp(src) · weight` (plain sum, no blending): motion-blur sub-samples accumulate
/// straight into one buffer instead of one full-size image per sample.
pub fn accumulate_warp(dst: &mut Image, src: &Image, m: &Mat3, sampling: Sampling, weight: f32) {
    WarpSource::new(src).accumulate(dst, m, sampling, weight);
}

/// Choose the box-filter depth and map the inverse into that level's pixel space.
/// CPU and GPU halve once below half scale, then stop when either side reaches one.
pub fn warp_level(m: &Mat3, inv: &mut Mat3, width: u32, height: u32) -> usize {
    level_geometry(m, inv, width, height).0
}

// Predict the actual odd-sized level without allocating its pixels during crop admission.
fn level_geometry(m: &Mat3, inv: &mut Mat3, mut width: u32, mut height: u32) -> (usize, [u32; 2]) {
    let mut depth = 0;
    let mut scale = m.mean_scale();
    if scale < 0.5 && m.is_affine() {
        let mut factor = 1.0;
        loop {
            depth += 1;
            factor *= 0.5;
            scale *= 2.0;
            width = width.div_ceil(2);
            height = height.div_ceil(2);
            if scale >= 0.5 || width <= 1 || height <= 1 {
                break;
            }
        }
        *inv = Mat3::scale(vec2(factor, factor)) * *inv;
    }
    (depth, [width, height])
}

/// A single placement's source and lazily filtered levels. Each level has its own
/// transparency map because the shutter can span several sampling scales.
pub struct WarpSource<'a> {
    src: &'a Image,
    clear: Option<ClearTiles>,
    reduced: Vec<(Image, Option<ClearTiles>)>,
}

struct LocalLevel {
    img: Image,
    window: window::Window,
    clear: Option<ClearTiles>,
}

struct ShutterPose {
    at: Landing,
    inv: Mat3,
    depth: usize,
    skip_clear: bool,
    count: usize,
}

struct ShutterPlan {
    poses: Vec<ShutterPose>,
    bounds: [usize; 4],
    weight: f32,
}

// Stepped animation can visit the same pose many times within a shutter.
// Never group across another pose or approximate a subpixel transform.
fn shutter_runs(matrices: &[Mat3]) -> impl Iterator<Item = (&Mat3, usize)> {
    matrices.chunk_by(|a, b| a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(x, y)| x.to_bits() == y.to_bits())).map(|run| (&run[0], run.len()))
}

// The affine bottom row alone does not rule out overflow in inverse cofactors.
fn finite_affine(m: &Mat3) -> bool {
    m.is_affine() && m.0.iter().flatten().all(|x| x.is_finite())
}

impl<'a> WarpSource<'a> {
    pub fn new(src: &'a Image) -> Self {
        Self { src, clear: None, reduced: Vec::new() }
    }

    fn level(&mut self, m: &Mat3, inv: &mut Mat3) -> (&Image, &mut Option<ClearTiles>) {
        let depth = warp_level(m, inv, self.src.width, self.src.height);
        self.level_at(depth)
    }

    fn level_at(&mut self, depth: usize) -> (&Image, &mut Option<ClearTiles>) {
        if depth == 0 {
            return (self.src, &mut self.clear);
        }
        while self.reduced.len() < depth {
            let prev = self.reduced.last().map_or(self.src, |(img, _)| img);
            self.reduced.push((half(prev), None));
        }
        let (img, clear) = &mut self.reduced[depth - 1];
        (img, clear)
    }

    /// A local level belongs to these landings alone. Never install it as
    /// a whole-image level or rebuild it over an existing complete pyramid.
    fn local_levels(&self, poses: &[ShutterPose], sampling: Sampling) -> Vec<Option<LocalLevel>> {
        if !self.reduced.is_empty() || self.src.data.len() < 64 * 1024 {
            return Vec::new();
        }
        window::levels(self.src, poses, sampling).unwrap_or_default()
    }

    /// Accumulate an unclipped, non-stencil affine shutter in row scratch.
    /// A refusal leaves the target unchanged. The caller still owns quantisation.
    pub fn blend_shutter(&mut self, dst: &mut Image, matrices: &[Mat3], opts: &WarpOpts) -> bool {
        opts.clip.is_none() && !opts.mode.is_stencil() && self.blend_shutter_changed(dst, matrices, opts, None).is_some()
    }

    /// Also accepts clips and stencils, returning a conservative half-open rectangle
    /// of writes. When the canvas is already quantised to `levels`, restore that
    /// invariant after blending each row. Never quantise the individual samples.
    pub fn blend_shutter_changed(&mut self, dst: &mut Image, matrices: &[Mat3], opts: &WarpOpts, levels: Option<f32>) -> Option<[u32; 4]> {
        let size = (dst.width, dst.height);
        self.blend_shutter_at(dst, size, (0, 0), matrices, opts, levels)
    }

    /// Blend into a compact backdrop at a canvas origin. The returned bounds,
    /// inverse sampling grid, clip and dissolve seed all use canvas coordinates.
    pub fn blend_shutter_at(
        &mut self,
        dst: &mut Image,
        size: (u32, u32),
        (x, y): (u32, u32),
        matrices: &[Mat3],
        opts: &WarpOpts,
        levels: Option<f32>,
    ) -> Option<[u32; 4]> {
        let (right, bottom) = (x.checked_add(dst.width)?, y.checked_add(dst.height)?);
        if matrices.len() < 2 || right > size.0 || bottom > size.1 {
            return None;
        }
        let mut opts = *opts;
        if (dst.width, dst.height) != size {
            let storage = Rect::new(f64::from(x), f64::from(y), f64::from(right), f64::from(bottom));
            opts.clip = Some(opts.clip.map_or(storage, |c| c.intersect(&storage)));
        }
        let plan = self.plan_shutter(size, matrices, opts.sampling, opts.clip)?;
        Some(self.draw_shutter(dst, (x as usize, y as usize), plan, &opts, levels))
    }

    /// Composite a single stencil onto a backdrop holding exactly its clip.
    /// False leaves the backdrop untouched. The caller owns quantisation.
    pub fn stencil_at(&mut self, dst: &mut Image, size: (u32, u32), (x, y): (u32, u32), m: &Mat3, opts: &WarpOpts) -> bool {
        let (Some(right), Some(bottom)) = (x.checked_add(dst.width), y.checked_add(dst.height)) else { return false };
        let storage = Rect::new(f64::from(x), f64::from(y), f64::from(right), f64::from(bottom));
        if right > size.0 || bottom > size.1 || opts.clip != Some(storage) || !opts.mode.is_stencil() || !finite_affine(m) {
            return false;
        }
        let Some(mut inv) = m.inverse().filter(finite_affine) else { return false };
        if dst.is_empty() || opts.opacity <= 0.0 {
            return true;
        }
        if !self.src.is_empty()
            && let Some(at) = Landing::new(size, self.src, m, opts.clip)
        {
            let (img, _) = self.level(m, &mut inv);
            sampled_rows_at(dst, (x as usize, y as usize), img, &inv, at, opts);
        } else {
            // The entire local image lies inside the requested clip.
            let _ = miss(dst, opts.mode, None);
        }
        true
    }

    /// Render a moving layer or matte over transparent black. Keep only the
    /// final crop and one row of weighted sums per parallel job.
    pub fn isolated_shutter(&mut self, size: (u32, u32), matrices: &[Mat3], sampling: Sampling, opacity: f32) -> Option<(Image, u32, u32)> {
        self.isolated_shutter_window(size, matrices, sampling, opacity, None)
    }

    /// Restrict shutter storage to the consumer's window. Missing poses still
    /// contribute to the denominator, and sampling uses the full canvas grid.
    pub fn isolated_shutter_window(
        &mut self,
        size: (u32, u32),
        matrices: &[Mat3],
        sampling: Sampling,
        opacity: f32,
        clip: Option<Rect>,
    ) -> Option<(Image, u32, u32)> {
        if matrices.len() < 2 {
            return None;
        }
        let (plan, mut crop) = self.isolated_plan(size, matrices, sampling, clip)?;
        let [left, top, _, _] = plan.bounds;
        let opts = WarpOpts { sampling, opacity, ..Default::default() };
        self.draw_shutter(&mut crop, (left, top), plan, &opts, None);
        Some((crop, left as u32, top as u32))
    }

    // Apply the storage limit to the part of each rotated pose that the
    // sampler can actually visit. Missing poses still count in plan.weight.
    fn isolated_plan(&self, size: (u32, u32), matrices: &[Mat3], sampling: Sampling, clip: Option<Rect>) -> Option<(ShutterPlan, Image)> {
        let plan = self.plan_shutter(size, matrices, sampling, clip)?;
        let [left, top, right, bottom] = plan.bounds;
        let (w, h) = (right - left, bottom - top);
        let area = u64::from(size.0) * u64::from(size.1);
        if w as u64 * h as u64 > area - area / 4 {
            return None;
        }
        // A small fraction of a virtual canvas can still overflow the
        // pixel count on 32-bit targets or the byte layout on 64-bit ones.
        let pixels = w.checked_mul(h)?;
        let mut data = Vec::new();
        data.try_reserve_exact(pixels).ok()?;
        data.resize(pixels, [0.0; 4]);
        Some((plan, Image { width: w as u32, height: h as u32, data }))
    }

    // Finish planning every sample before touching the destination or building
    // mip levels. A late singular transform must refuse the entire shutter.
    fn plan_shutter(&self, size: (u32, u32), matrices: &[Mat3], sampling: Sampling, clip: Option<Rect>) -> Option<ShutterPlan> {
        if matrices.is_empty() || self.src.is_empty() {
            return None;
        }
        let mut poses = Vec::with_capacity(matrices.len());
        let mut bounds = [0; 4];
        for (m, count) in shutter_runs(matrices) {
            if !finite_affine(m) {
                return None;
            }
            let mut inv = m.inverse().filter(finite_affine)?;
            let limit = f64::MAX / (4.0 * f64::from(u32::MAX));
            if !inv.0.iter().flatten().all(|v| v.abs() <= limit) {
                return None;
            }
            let Some(mut at) = Landing::new(size, self.src, m, clip) else { continue };
            if at.cols.is_empty() || at.y.is_empty() {
                continue;
            }
            let (depth, dims) = level_geometry(m, &mut inv, self.src.width, self.src.height);
            if !finite_affine(&inv) {
                return None;
            }
            if !at.trim_corner(size, &inv, dims, clip) {
                continue;
            }
            let skip_clear = ClearTiles::use_for(sampling, &inv, at.cols.len(), at.y.len());
            bounds = union(bounds, [at.cols.start, at.y.start, at.cols.end, at.y.end]);
            poses.push(ShutterPose { at, inv, depth, skip_clear, count });
        }
        Some(ShutterPlan { poses, bounds, weight: 1.0 / matrices.len() as f32 })
    }

    fn draw_shutter(&mut self, dst: &mut Image, (ox, oy): (usize, usize), plan: ShutterPlan, opts: &WarpOpts, levels: Option<f32>) -> [u32; 4] {
        let ShutterPlan { poses, bounds, weight } = plan;
        // Stencil multiplies the backdrop by coverage, even in empty rows and
        // gaps between poses. Silhouette multiplies by one there, except when
        // zero times a non-finite opacity produces NaN. Keep blend_span's
        // actual arithmetic for signed zero, over-range and non-finite pixels.
        let exterior = matches!(opts.mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) || (opts.mode.is_stencil() && !opts.opacity.is_finite());
        let [left, top, right, bottom] = if exterior {
            let mut area = destination_bounds((ox as u32 + dst.width, oy as u32 + dst.height), opts.clip);
            area[0] = area[0].max(ox);
            area[1] = area[1].max(oy);
            area
        } else {
            bounds
        };
        if left >= right || top >= bottom {
            return [0; 4];
        }
        let local = self.local_levels(&poses, opts.sampling);
        for pose in &poses {
            if local.get(pose.depth).is_none_or(Option::is_none) {
                let (img, tiles) = self.level_at(pose.depth);
                if pose.skip_clear {
                    ClearTiles::prepare(tiles, img, opts.sampling);
                }
            }
        }
        // All mip levels are stable now. Preserve each warp's sampling origin
        // and the original matrix order, including the weight of absent samples.
        let rows: Vec<_> = poses
            .iter()
            .map(|ShutterPose { at, inv, depth, skip_clear, count }| {
                let level = local.get(*depth).and_then(Option::as_ref);
                let (img, tiles) = if let Some(level) = level {
                    (&level.img, &level.clear)
                } else if *depth == 0 {
                    (self.src, &self.clear)
                } else {
                    let (img, tiles) = &self.reduced[*depth - 1];
                    (img, tiles)
                };
                let row = AffineRow {
                    window: level.map(|l| l.window),
                    img,
                    clear: if *skip_clear { tiles.as_ref() } else { None },
                    inv,
                    sampling: opts.sampling,
                    opacity: 1.0,
                    levels: None,
                    x0: at.x.start,
                    x1: at.x.end,
                    cols: at.cols.clone(),
                };
                (at.y.clone(), row, *count)
            })
            .collect();
        let stride = dst.width as usize;
        let band = (bottom - top).div_ceil(rayon::current_num_threads().saturating_mul(4));
        dst.data[(top - oy) * stride..(bottom - oy) * stride]
            .par_chunks_mut(stride)
            .enumerate()
            .with_min_len(band)
            .map_init(
                || (vec![[0.0; 4]; right - left], Vec::new()),
                |(scratch, spans), (i, dst)| {
                    let y = top + i;
                    let mut changed = if exterior { RowSpan { a: left, b: right } } else { RowSpan::NONE };
                    for (range, row, count) in &rows {
                        if range.contains(&y) {
                            let touched = row.draw(y, scratch, left, &ShutterSum { weight, count: *count });
                            changed.record(touched, spans);
                        }
                    }
                    // Each filtered contribution has been added in shutter order.
                    // Blend each union interval once in absolute coordinates.
                    let mut bounds = [0; 4];
                    changed.visit_union(spans, |a, b| {
                        let sum = &mut scratch[a - left..b - left];
                        let out = &mut dst[a - ox..b - ox];
                        Image::blend_span(out, sum, (a, y), opts.mode, opts.opacity, opts.seed);
                        if let Some(l) = levels {
                            crate::quantize_row(out, l);
                        }
                        sum.fill([0.0; 4]);
                        bounds = union(bounds, [a, y, b, y + 1]);
                    });
                    bounds
                },
            )
            .reduce(|| [0; 4], union)
            .map(|v| v as u32)
    }

    /// A small affine placement on transparent black and its canvas origin. One
    /// matrix uses Normal blending. Several use the shutter's weighted sum before
    /// opacity and blend. Return None to keep the whole-image path.
    pub fn isolated(&mut self, size: (u32, u32), matrices: &[Mat3], opts: &WarpOpts) -> Option<(Image, u32, u32)> {
        if opts.mode != BlendMode::Normal || opts.opacity <= 0.0 {
            return None;
        }
        let (plan, mut dst) = self.isolated_plan(size, matrices, opts.sampling, opts.clip)?;
        let ShutterPlan { poses, bounds: [left, top, _, _], weight } = plan;
        let mut local = self.local_levels(&poses, opts.sampling);
        for ShutterPose { at: Landing { x, y, cols }, inv, depth, count, .. } in poses {
            let (source, tiles) = if let Some(level) = local.get_mut(depth).and_then(Option::as_mut) {
                ((&level.img, Some(level.window)), &mut level.clear)
            } else {
                let (img, tiles) = self.level_at(depth);
                ((img, None), tiles)
            };
            let opacity = if matrices.len() == 1 { opts.opacity } else { 1.0 };
            let rows = AffineRows { sampling: opts.sampling, opacity, quantize: None, bounds: [x.start, x.end, y.start, y.end], cols };
            if matrices.len() == 1 {
                affine_rows_at(&mut dst, (left, top), source, tiles, &inv, rows, &Over);
            } else {
                affine_rows_at(&mut dst, (left, top), source, tiles, &inv, rows, &ShutterSum { weight, count });
            }
        }
        Some((dst, left as u32, top as u32))
    }

    /// Like [`accumulate_warp`], reusing levels across samples of this source.
    pub fn accumulate(&mut self, dst: &mut Image, m: &Mat3, sampling: Sampling, weight: f32) {
        let opts = WarpOpts { sampling, ..Default::default() };
        if m.is_affine() && m.inverse().is_some_and(|i| i.is_affine()) {
            composite_warp_impl(dst, self, m, &opts, true, Some(weight), None);
            return;
        }
        let mut tmp = Image::new(dst.width, dst.height);
        composite_warp(&mut tmp, self.src, m, &opts);
        dst.data.par_iter_mut().zip(tmp.data.par_iter()).for_each(|(d, s)| {
            for c in 0..4 {
                d[c] += s[c] * weight;
            }
        });
    }
}

/// The straightforward per-pixel implementation (reference for the fast path's tests).
pub fn composite_warp_reference(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts) {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, false, None, None);
}

/// Bilinear blend of four taps (same operation order as [`Image::sample_bilinear`]).
#[inline(always)]
pub(crate) fn bilerp(a: Px, b: Px, c: Px, d: Px, tx: f32, ty: f32) -> Px {
    let mut o = [0.0; 4];
    for i in 0..4 {
        let top = a[i] + (b[i] - a[i]) * tx;
        let bot = c[i] + (d[i] - c[i]) * tx;
        o[i] = top + (bot - top) * ty;
    }
    o
}

/// Side of the square source tiles of [`ClearTiles`].
const TILE: usize = 16;
/// Side of the larger squares, of whole tiles, that are looked at together: most of a thin ring's
/// picture is far from what it shows.
const WIDE: usize = 128;

/// Transparent source tiles including the filter footprint about each
/// floor(position - 0.5) in the tile. Bilinear reads offsets 0..=1 and
/// bicubic reads -1..=2 on both axes. Exterior taps are transparent.
#[derive(Debug)]
pub struct ClearTiles {
    size: (u32, u32),
    cols: usize,
    cubic: bool,
    /// [`UNSEEN`] until a sample lands in the tile, then [`CLEAR`] or [`DRAWN`].
    tiles: Vec<AtomicU8>,
    /// The same of the [`WIDE`] squares with a clear tile that was seen.
    wide: Vec<AtomicU8>,
}

const UNSEEN: u8 = 0;
const CLEAR: u8 = 1;
const DRAWN: u8 = 2;

impl ClearTiles {
    pub fn new(img: &Image) -> ClearTiles {
        Self::for_filter(img, Sampling::Bilinear)
    }

    fn use_for(sampling: Sampling, inv: &Mat3, width: usize, height: usize) -> bool {
        // Looking up a cubic footprint is amortised over long runs. Keep
        // tiny clips and direct whole-pixel copies on their ordinary paths.
        let useful = sampling == Sampling::Bilinear || (sampling == Sampling::Bicubic && width >= RUN && height >= TILE);
        useful && !is_whole_shift(inv)
    }

    fn prepare<'a>(tiles: &'a mut Option<Self>, img: &Image, sampling: Sampling) -> &'a Self {
        // A source can be drawn with multiple filters. A wider proof is
        // sufficient for bilinear, but never reuse a narrower one for cubic.
        if sampling == Sampling::Bicubic && tiles.as_ref().is_some_and(|map| !map.cubic) {
            *tiles = None;
        }
        tiles.get_or_insert_with(|| Self::for_filter(img, sampling))
    }

    fn for_filter(img: &Image, sampling: Sampling) -> Self {
        let count = |side: usize| (img.width as usize).div_ceil(side) * (img.height as usize).div_ceil(side);
        let unseen = |n: usize| (0..n).map(|_| AtomicU8::new(UNSEEN)).collect();
        Self {
            size: (img.width, img.height),
            cols: (img.width as usize).div_ceil(TILE),
            cubic: sampling == Sampling::Bicubic,
            tiles: unseen(count(TILE)),
            wide: unseen(count(WIDE)),
        }
    }

    /// The bytes it takes.
    pub fn size(&self) -> usize {
        self.tiles.len() + self.wide.len()
    }

    /// Whether the tile of `img` (always the same one) that has pixel (`x`, `y`) is clear.
    #[inline(always)]
    fn is_clear(&self, img: &Image, x: usize, y: usize) -> bool {
        let Some(tile) = self.tiles.get((y / TILE) * self.cols + x / TILE) else { return false };
        match tile.load(Ordering::Relaxed) {
            // (threads that look at once find the same)
            UNSEEN => self.look(img, x / TILE, y / TILE, tile),
            state => state == CLEAR,
        }
    }

    /// The side of a clear square around a pixel in a clear tile.
    #[inline(always)]
    fn clear_side(&self, img: &Image, x: usize, y: usize) -> usize {
        let Some(wide) = self.wide.get(y / WIDE * (img.width as usize).div_ceil(WIDE) + x / WIDE) else { return TILE };
        let clear = match wide.load(Ordering::Relaxed) {
            UNSEEN => self.look_wide(img, x / WIDE, y / WIDE, wide),
            state => state == CLEAR,
        };
        if clear { WIDE } else { TILE }
    }

    #[cold]
    fn look_wide(&self, img: &Image, wx: usize, wy: usize, wide: &AtomicU8) -> bool {
        let part = |i: usize, size: u32| (i * WIDE..((i + 1) * WIDE).min(size as usize)).step_by(TILE);
        let clear = part(wy, img.height).all(|y| part(wx, img.width).all(|x| self.is_clear(img, x, y)));
        wide.store(if clear { CLEAR } else { DRAWN }, Ordering::Relaxed);
        clear
    }

    #[cold]
    fn look(&self, img: &Image, tx: usize, ty: usize, tile: &AtomicU8) -> bool {
        let (w, h) = (img.width as usize, img.height as usize);
        let extra = usize::from(self.cubic);
        let taps = |start: usize, end| start.saturating_sub(extra)..start.saturating_add(TILE + 1 + extra).min(end);
        let xs = taps(tx * TILE, w);
        let clear = taps(ty * TILE, h).all(|y| img.data[y * w..][xs.clone()].iter().all(|p| p[3] == 0.0));
        tile.store(if clear { CLEAR } else { DRAWN }, Ordering::Relaxed);
        clear
    }
}

/// A run of samples along a row of the source.
struct Steps {
    /// From one sample to the next, and one over that.
    step: Vec2,
    inv: Vec2,
}

impl Steps {
    /// How many of the `max` samples after the one with top-left tap `(x, y)` have theirs in the
    /// same square of `side` (or fewer, never more). `at(n)`: where sample `n` after it is, before
    /// its floor.
    #[inline(always)]
    fn same_square(&self, size: (u32, u32), (x, y): (usize, usize), side: usize, max: usize, at: impl Fn(usize) -> Vec2) -> usize {
        let start = at(0);
        let room = |tap: usize, size: u32, p: f64, step: f64, inv: f64| {
            if step == 0.0 {
                return max;
            }
            let first = tap / side * side;
            // (the last pixel is no top-left tap)
            let edge = if step > 0.0 { first.saturating_add(side).min(size as usize - 1) } else { first };
            let n = (edge as f64 - p) * inv;
            // (one that lands on the edge is in the next square)
            let whole = n as usize;
            if whole as f64 == n { whole.saturating_sub(1) } else { whole }
        };
        let n = room(x, size.0, start.x, self.step.x, self.inv.x).min(room(y, size.1, start.y, self.step.y, self.inv.y)).min(max);
        // Positions only grow or only shrink along a row, so where the last one is in the square the
        // ones before it are too, however they were rounded.
        let end = at(n);
        let inside = |p: f64, tap: usize, size: u32| p >= 0.0 && p as usize / side == tap / side && (p as usize) < size.saturating_sub(1) as usize;
        if inside(end.x, x, size.0) && inside(end.y, y, size.1) { n } else { 0 }
    }
}

/// Bilinear sample with an unchecked interior fast path; `None` when every interior tap is in a
/// [`ClearTiles`] tile (the sample would have zero alpha).
#[inline(always)]
fn sample_bilinear_fast(img: &Image, clear: &ClearTiles, x: f64, y: f64) -> Option<Px> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let (w, h) = (img.width as usize, img.height as usize);
    // (from 0 up the conversion rounds down; x86-64's baseline has no instruction for `floor`)
    if fx >= 0.0 && fy >= 0.0 {
        let (xi, yi) = (fx as usize, fy as usize);
        if xi < w.saturating_sub(1) && yi < h.saturating_sub(1) {
            if clear.is_clear(img, xi, yi) {
                return None;
            }
            let tx = (fx - xi as f64) as f32;
            let ty = (fy - yi as f64) as f32;
            let i = yi * w + xi;
            let row0 = &img.data[i..i + 2];
            let row1 = &img.data[i + w..i + w + 2];
            return Some(bilerp(row0[0], row0[1], row1[0], row1[1], tx, ty));
        }
    }
    Some(img.sample_bilinear(x, y))
}

/// Index range `[lo, hi)` of `i` in `0..n` for which `p0 + i·s` may lie in `[min, max]`
/// (conservative by one step on each side; callers still check per pixel).
fn span(p0: f64, s: f64, min: f64, max: f64, n: usize) -> (usize, usize) {
    if !p0.is_finite() || !s.is_finite() || n == 0 {
        return (0, n);
    }
    if s == 0.0 {
        return if p0 >= min && p0 <= max { (0, n) } else { (0, 0) };
    }
    // Near a quarter turn, a tiny step can still cross the edge of a wide
    // row. When one step is close to the rounding error at either boundary,
    // compare the two actual endpoints and let Line::sample check the taps.
    if s.abs() <= (4.0 * f64::EPSILON * min.abs().max(max.abs())).max(1e-12) {
        let last = p0 + s * (n - 1) as f64;
        return if p0.max(last) >= min && p0.min(last) <= max { (0, n) } else { (0, 0) };
    }
    let (a, b) = ((min - p0) / s, (max - p0) / s);
    let (a, b) = if a < b { (a, b) } else { (b, a) };
    let lo = (a.floor() - 1.0).max(0.0);
    let hi = (b.ceil() + 2.0).min(n as f64);
    if hi <= lo { (0, 0) } else { (lo as usize, hi as usize) }
}

/// Columns `[a, b)` of one destination row that a warp changed (`a == b`: none).
#[derive(Clone, Copy)]
struct RowSpan {
    a: usize,
    b: usize,
}

impl RowSpan {
    const NONE: RowSpan = RowSpan { a: usize::MAX, b: 0 };
    /// Absorb an empty, touching or overlapping span. Leave a gap to the caller.
    fn include(&mut self, other: Self) -> bool {
        if other.a >= other.b {
            return true;
        }
        if self.a < self.b && (self.b < other.a || other.b < self.a) {
            return false;
        }
        self.a = self.a.min(other.a);
        self.b = self.b.max(other.b);
        true
    }

    #[inline(always)]
    fn add(&mut self, x: usize) {
        self.a = self.a.min(x);
        self.b = x + 1;
    }

    // The usual overlapping shutter needs no additional allocation.
    fn record(&mut self, next: Self, spans: &mut Vec<Self>) {
        if !self.include(next) {
            spans.push(*self);
            *self = next;
        }
    }

    // Sort only the support, after all rounded additions in shutter order.
    // A returning pose can bridge two previously disjoint spans.
    fn visit_union(mut self, spans: &mut Vec<Self>, mut visit: impl FnMut(usize, usize)) {
        if !spans.is_empty() {
            spans.push(self);
            spans.sort_unstable_by_key(|s| s.a);
            self = Self::NONE;
            for next in spans.drain(..) {
                if !self.include(next) {
                    visit(self.a, self.b);
                    self = next;
                }
            }
        }
        if self.a < self.b {
            visit(self.a, self.b);
        }
    }
}

/// Union of changed pixels as `[x0, y0, x1, y1]` (half-open; `x0 >= x1` when empty).
fn union(r: [usize; 4], q: [usize; 4]) -> [usize; 4] {
    match (r[0] < r[2], q[0] < q[2]) {
        (false, _) => q,
        (_, false) => r,
        _ => [r[0].min(q[0]), r[1].min(q[1]), r[2].max(q[2]), r[3].max(q[3])],
    }
}

/// Sampling, blending and destination bounds for an affine row operation.
struct AffineRows {
    sampling: Sampling,
    opacity: f32,
    quantize: Option<f32>,
    /// Columns the row positions count over, and rows to draw.
    bounds: [usize; 4],
    /// Columns to draw, within the bounds.
    cols: std::ops::Range<usize>,
}

/// One row at a time of an affine warp of `img`.
struct AffineRow<'a> {
    window: Option<window::Window>,
    img: &'a Image,
    clear: Option<&'a ClearTiles>,
    inv: &'a Mat3,
    sampling: Sampling,
    opacity: f32,
    /// To quantise to, and one over them.
    levels: Option<(f32, f32)>,
    /// Columns the positions count over.
    x0: usize,
    x1: usize,
    /// Columns to draw, within those.
    cols: std::ops::Range<usize>,
}

/// Pure integer translation: every sample lands on a pixel centre, so all filters return the
/// source pixel itself (bicubic still clamps negatives, as in the reference).
fn is_whole_shift(inv: &Mat3) -> bool {
    let m = inv.0;
    m[0][0] == 1.0 && m[1][1] == 1.0 && m[0][1] == 0.0 && m[1][0] == 0.0 && m[0][2].fract() == 0.0 && m[1][2].fract() == 0.0
}

/// How a row's samples go onto the canvas.
trait Mix: Sync {
    /// Draws the visible ones of `src` (columns `x` on, row `y`) over `row`.
    fn run<D: Dot>(&self, row: &mut [D], src: &[Px], at: (usize, usize), opacity: f32, levels: Option<(f32, f32)>);
}

/// Normal blending.
struct Over;

impl Mix for Over {
    #[inline(always)]
    fn run<D: Dot>(&self, row: &mut [D], src: &[Px], _: (usize, usize), opacity: f32, levels: Option<(f32, f32)>) {
        over_row(row, src, opacity, levels);
    }
}

/// A blend of the pixel below, the sample, and its column and row.
struct Each<F>(F);

impl<F: Fn(Px, Px, u32, u32) -> Px + Sync> Mix for Each<F> {
    #[inline(always)]
    fn run<D: Dot>(&self, row: &mut [D], src: &[Px], (x, y): (usize, usize), opacity: f32, levels: Option<(f32, f32)>) {
        for (i, (d, s)) in row.iter_mut().zip(src).enumerate().filter(|(_, (_, s))| !is_clear(s)) {
            *d = D::of((self.0)(d.px(), faded(*s, opacity), (x + i) as u32, y as u32), levels);
        }
    }
}

// Sample a run once, but keep the original number of rounded additions.
// Multiplying the weight by count changes floating point results.
struct ShutterSum {
    weight: f32,
    count: usize,
}

impl Mix for ShutterSum {
    #[inline(always)]
    fn run<D: Dot>(&self, row: &mut [D], src: &[Px], at: (usize, usize), opacity: f32, levels: Option<(f32, f32)>) {
        let k = self.weight;
        if self.count == 1 {
            let add = Each(|d: Px, s: Px, _: u32, _: u32| [d[0] + s[0] * k, d[1] + s[1] * k, d[2] + s[2] * k, d[3] + s[3] * k]);
            add.run(row, src, at, opacity, levels);
        } else {
            let add = Each(|mut d: Px, s: Px, _: u32, _: u32| {
                let delta = s.map(|v| v * k);
                for _ in 0..self.count {
                    for i in 0..4 {
                        d[i] += delta[i];
                    }
                }
                d
            });
            add.run(row, src, at, opacity, levels);
        }
    }
}

/// Samples taken before they are blended together.
const RUN: usize = 64;

// Shared by admission and drawing. Include the sampler's apron even when the
// last source texel is only a faint halo at the edge of a padded effect.
#[inline(always)]
fn visible_span(inv: &Mat3, [width, height]: [u32; 2], x: std::ops::Range<usize>, cols: &std::ops::Range<usize>, y: usize) -> (usize, usize) {
    let p0 = window::start(inv, x.start, y);
    let (ax, bx) = span(p0.x, inv.0[0][0], -1.0, width as f64 + 1.0, x.len());
    let (ay, by) = span(p0.y, inv.0[1][0], -1.0, height as f64 + 1.0, x.len());
    (ax.max(ay).max(cols.start - x.start), bx.min(by).min(cols.end - x.start))
}

impl AffineRow<'_> {
    /// The columns of row `y` that may show the source, counted from `x0`.
    #[inline(always)]
    fn visible(&self, y: usize) -> (usize, usize) {
        let (w, h) = self.window.map_or((self.img.width, self.img.height), |window| window.size);
        visible_span(self.inv, [w, h], self.x0..self.x1, &self.cols, y)
    }

    /// For a whole shift: the columns of row `y` on the source, and the index of the first one's
    /// pixel there.
    #[inline(always)]
    fn shifted(&self, y: usize) -> Option<(std::ops::Range<usize>, usize)> {
        let (lo, hi) = self.visible(y);
        let m = self.inv.0;
        let sy = (y as i64).checked_add(m[1][2] as i64)?;
        let (width, dx) = (self.img.width as i64, m[0][2] as i64);
        if lo >= hi || sy < 0 || sy >= self.img.height as i64 {
            return None;
        }
        let from = ((self.x0 + lo) as i64).max(dx.checked_neg()?);
        let to = ((self.x0 + hi) as i64).min(width.saturating_sub(dx));
        if from >= to {
            return None;
        }
        let start = (sy as usize).checked_mul(self.img.width as usize)?.checked_add((from + dx) as usize)?;
        Some((from as usize..to as usize, start))
    }

    /// Blend the visible source samples into destination row `y`; the columns changed.
    #[inline(always)]
    fn draw<D: Dot>(&self, y: usize, row: &mut [D], left: usize, mix: &impl Mix) -> RowSpan {
        let mut changed = RowSpan::NONE;
        let mut run = |x: usize, samples: &[Px]| {
            let Some(first) = samples.iter().position(|s| !is_clear(s)) else { return };
            let last = samples.iter().rposition(|s| !is_clear(s)).unwrap_or(first);
            mix.run(&mut row[x - left + first..=x - left + last], &samples[first..=last], (x + first, y), self.opacity, self.levels);
            changed.add(x + first);
            changed.add(x + last);
        };
        if is_whole_shift(self.inv) {
            let Some((cols, from)) = self.shifted(y) else { return RowSpan::NONE };
            let samples = &self.img.data[from..from + cols.len()];
            if self.sampling != Sampling::Bicubic {
                run(cols.start, samples);
                return changed;
            }
            let mut positive = [[0.0; 4]; RUN];
            for (i, samples) in samples.chunks(RUN).enumerate() {
                for (p, s) in positive.iter_mut().zip(samples) {
                    *p = s.map(|v| v.max(0.0));
                }
                run(cols.start + i * RUN, &positive[..samples.len()]);
            }
            return changed;
        }
        let (mut at, hi) = self.visible(y);
        let line = self.line(y);
        while at < hi {
            if let Some(next) = line.after_clear(at, hi) {
                at = next;
                continue;
            }
            let mut samples = [[0.0; 4]; RUN];
            let n = line.sample(at, &mut samples[..RUN.min(hi - at)]);
            run(self.x0 + at, &samples[..n]);
            at += n.max(1);
        }
        changed
    }

    fn line(&self, y: usize) -> Line<'_> {
        let m = self.inv.0;
        let step = vec2(m[0][0], m[1][0]);
        Line {
            img: self.img,
            clear: self.clear,
            sampling: self.sampling,
            start: window::start(self.inv, self.x0, y),
            steps: Steps { step, inv: vec2(1.0 / step.x, 1.0 / step.y) },
            origin: self.window.map(|window| window.origin),
        }
    }
}

/// Where a row of the destination falls on the source.
struct Line<'a> {
    origin: Option<Vec2>,
    img: &'a Image,
    clear: Option<&'a ClearTiles>,
    sampling: Sampling,
    start: Vec2,
    steps: Steps,
}

impl Line<'_> {
    /// Where sample `i` is.
    #[inline(always)]
    fn place(&self, i: usize) -> Vec2 {
        let p = window::point(self.start, self.steps.step, i);
        self.origin.map_or(p, |origin| p - origin)
    }

    /// If sample `at` is in a clear tile: the next one, before `hi`, that may not be.
    #[inline(always)]
    fn after_clear(&self, at: usize, hi: usize) -> Option<usize> {
        let clear = self.clear?;
        let tap = |n: usize| self.place(at + n) - vec2(0.5, 0.5);
        let (p, size) = (tap(0), (self.img.width, self.img.height));
        // (a stretched layer's rows may run far off the source: compared before they are whole)
        let (right, bottom) = (f64::from(size.0) - 1.0, f64::from(size.1) - 1.0);
        if !(p.x >= 0.0 && p.y >= 0.0 && p.x < right && p.y < bottom) {
            return None;
        }
        let (x, y) = (p.x as usize, p.y as usize);
        if !clear.is_clear(self.img, x, y) {
            return None;
        }
        let side = clear.clear_side(self.img, x, y);
        Some(at + 1 + self.steps.same_square(size, (x, y), side, hi - at - 1, tap))
    }

    /// The samples from `at` on, up to one in a clear tile; how many. Those off the source are left
    /// as they are.
    #[inline(always)]
    fn sample(&self, at: usize, samples: &mut [Px]) -> usize {
        let img = self.img;
        let (iw, ih) = (img.width as f64, img.height as f64);
        for (i, to) in samples.iter_mut().enumerate() {
            let p = self.place(at + i);
            if p.x < -1.0 || p.y < -1.0 || p.x > iw + 1.0 || p.y > ih + 1.0 {
                continue;
            }
            *to = match (self.sampling, self.clear) {
                (Sampling::Nearest, _) => img.get(p.x.floor() as i64, p.y.floor() as i64),
                (Sampling::Bilinear, Some(clear)) => match sample_bilinear_fast(img, clear, p.x, p.y) {
                    Some(s) => s,
                    None => return i,
                },
                (Sampling::Bilinear, None) => img.sample_bilinear(p.x, p.y),
                (Sampling::Bicubic, _) => img.sample_bicubic(p.x, p.y),
            };
        }
        samples.len()
    }
}

/// Blend visible source samples and return the rectangle of changed pixels.
fn affine_rows(dst: &mut Image, img: &Image, tiles: &mut Option<ClearTiles>, inv: &Mat3, rows: AffineRows, mix: &impl Mix) -> [usize; 4] {
    affine_rows_at(dst, (0, 0), (img, None), tiles, inv, rows, mix)
}

// Subtract the crop origin only when indexing storage. Moving the matrix instead
// changes inverse rounding at half-pixel boundaries, even for nearest sampling.
fn affine_rows_at(
    dst: &mut Image,
    (left, top): (usize, usize),
    (img, window): (&Image, Option<window::Window>),
    tiles: &mut Option<ClearTiles>,
    inv: &Mat3,
    rows: AffineRows,
    mix: &impl Mix,
) -> [usize; 4] {
    let AffineRows { sampling, opacity, quantize, bounds: [x0, x1, y0, y1], cols } = rows;
    let levels = quantize.map(|l| (l, 1.0 / l));
    let w = dst.width as usize;
    let clear = ClearTiles::use_for(sampling, inv, cols.len(), y1 - y0).then(|| ClearTiles::prepare(tiles, img, sampling));
    let warp = AffineRow { window, img, clear, inv, sampling, opacity, levels, x0, x1, cols };
    let empty = [usize::MAX, usize::MAX, 0, 0];
    dst.data
        .par_chunks_mut(w)
        .enumerate()
        .skip(y0 - top)
        .take(y1 - y0)
        .map(|(i, row)| {
            let y = i + top;
            let changed = warp.draw(y, row, left, mix);
            if changed.a < changed.b { [changed.a, y, changed.b, y + 1] } else { empty }
        })
        .reduce(|| empty, union)
}

/// Rows of the destination that [`draw_warps`] finishes at a time: few enough for a processor's
/// cache to hold them while one warp after another goes over them.
const BAND: usize = 16;

/// A warp to draw later, with others: see [`draw_warps`].
pub struct Warp<S> {
    src: S,
    /// The source in bytes, when it is known that way too.
    bytes: Option<Arc<Bytes>>,
    /// The source at a smaller size, for a warp that shrinks it.
    reduced: Option<Image>,
    window: Option<window::Window>,
    clear: Option<Arc<ClearTiles>>,
    inv: Mat3,
    opts: WarpOpts,
    quantize: Option<f32>,
    x: std::ops::Range<usize>,
    y: std::ops::Range<usize>,
    cols: std::ops::Range<usize>,
}

/// What is known of a source from other times it was drawn; asked only if it would be used.
pub struct Known<B, C> {
    /// Its pixels in bytes.
    pub bytes: B,
    /// Its clear tiles.
    pub clear: C,
}

/// What becomes of a warp that should be drawn later.
pub enum Planned<S> {
    Later(Box<Warp<S>>),
    /// It changes nothing.
    Nothing,
    /// It has to be drawn at once, by [`composite_warp_changed`].
    Now(S),
}

impl<S: AsRef<Image>> Warp<S> {
    /// [`composite_warp_changed`] onto a `width` x `height` image, for later. Everything it draws is
    /// quantised as it is there.
    pub fn plan(
        (width, height): (u32, u32),
        src: S,
        known: Known<impl FnOnce() -> Option<Arc<Bytes>>, impl FnOnce() -> Option<Arc<ClearTiles>>>,
        m: &Mat3,
        opts: &WarpOpts,
        quantize: Option<f32>,
    ) -> Planned<S> {
        let img = src.as_ref();
        if width == 0 || height == 0 || opts.opacity <= 0.0 {
            return Planned::Nothing;
        }
        if opts.mode.is_stencil() {
            return Planned::Now(src);
        }
        // A layer scaled to zero lands on no pixel. As in `miss`, only a stencil acts there.
        let Some(mut inv) = m.inverse().filter(|_| !img.is_empty()) else { return Planned::Nothing };
        let Some(mut at) = Landing::new((width, height), img, m, opts.clip) else { return Planned::Nothing };
        let (depth, dims) = level_geometry(m, &mut inv, img.width, img.height);
        // A cofactor may overflow even when the bottom row looks affine.
        // Decline before allocating any reduced pixels.
        if !finite_affine(&inv) {
            return Planned::Now(src);
        }
        if at.cols.len() >= 64 && at.y.len() >= 64 && !at.trim_corner((width, height), &inv, dims, opts.clip) {
            return Planned::Nothing;
        }
        let (reduced, window) = if depth > 0
            && let Some((small, window)) = window::reduce(img, std::iter::once((depth, &inv, &at)))
        {
            (Some(small), Some(window))
        } else {
            let mut reduced = None;
            for _ in 0..depth {
                reduced = Some(half(reduced.as_ref().unwrap_or(img)));
            }
            (reduced, None)
        };
        let Landing { x, y, cols } = at;
        let clear = ClearTiles::use_for(opts.sampling, &inv, cols.len(), y.len()).then(|| match &reduced {
            Some(small) => Arc::new(ClearTiles::for_filter(small, opts.sampling)),
            None if opts.sampling == Sampling::Bicubic => Arc::new(ClearTiles::for_filter(img, opts.sampling)),
            None => (known.clear)().filter(|c| c.size == (img.width, img.height)).unwrap_or_else(|| Arc::new(ClearTiles::new(img))),
        });
        let reads = reduced.is_none() && quantize == Some(255.0) && Self::is_copy(&inv, opts) && opts.sampling != Sampling::Bicubic;
        let bytes = if reads { (known.bytes)().filter(|b| b.width == img.width && b.px.len() == img.data.len()) } else { None };
        Planned::Later(Box::new(Warp { bytes, reduced, window, clear, inv, opts: *opts, quantize, x, y, cols, src }))
    }

    /// Whether a warp by `m` puts its source's pixels over the ones below as they are.
    pub fn is_copy(m: &Mat3, opts: &WarpOpts) -> bool {
        opts.mode == BlendMode::Normal && opts.opacity >= 1.0 && is_whole_shift(m)
    }

    /// Whether all destination writes fit in a half-open canvas rectangle.
    /// The interpolation origin can lie outside it.
    pub fn writes_inside(&self, [x0, y0, x1, y1]: [u32; 4]) -> bool {
        self.cols.start >= x0 as usize && self.y.start >= y0 as usize && self.cols.end <= x1 as usize && self.y.end <= y1 as usize
    }

    /// Bytes of the source it keeps.
    pub fn bytes(&self) -> usize {
        let px = |img: &Image| std::mem::size_of_val(img.data.as_slice());
        self.reduced.as_ref().map_or(0, px) + self.source_bytes()
    }

    /// Those of them that the caller's source takes, without what was made of it.
    pub fn source_bytes(&self) -> usize {
        std::mem::size_of_val(self.src.as_ref().data.as_slice())
    }

    /// Whether what it draws is rounded to bytes.
    pub fn draws_bytes(&self) -> bool {
        self.quantize == Some(255.0)
    }

    /// Draws what falls on the rows from `top` on in `band`, `width` pixels each.
    fn band<D: Dot>(&self, top: usize, left: usize, band: &mut [D], width: usize) {
        match self.opts.mode {
            BlendMode::Normal => self.rows(top, left, band, width, &Over),
            mode @ (BlendMode::Dissolve | BlendMode::DancingDissolve) => {
                let seed = self.opts.seed;
                self.rows(top, left, band, width, &Each(|d, s, x, y| blend_pixel(mode, d, s, hash_noise(x, y, seed))));
            }
            mode => self.rows(top, left, band, width, &Each(|d, s, _, _| blend_pixel(mode, d, s, 0.5))),
        }
    }

    fn affine_row(&self, cols: std::ops::Range<usize>) -> AffineRow<'_> {
        AffineRow {
            window: self.window,
            img: self.reduced.as_ref().unwrap_or(self.src.as_ref()),
            clear: self.clear.as_deref(),
            inv: &self.inv,
            sampling: self.opts.sampling,
            opacity: self.opts.opacity,
            levels: self.quantize.map(|l| (l, 1.0 / l)),
            x0: self.x.start,
            x1: self.x.end,
            cols,
        }
    }

    /// Intersect a wide rotated landing with both scan lines. Use the same
    /// inverse, mip dimensions, clip and origin as draw, including its filter
    /// margins. The second row may extend on either side of the first one.
    fn pair_columns(&self, top: usize) -> Option<std::ops::Range<usize>> {
        let rows = top.max(self.y.start)..top.saturating_add(2).min(self.y.end);
        if rows.is_empty() || self.cols.is_empty() {
            return None;
        }
        if self.cols.len() < 64 || (self.inv.0[1][0] == 0.0 && self.inv.0[0][1] == 0.0) {
            return Some(self.cols.clone());
        }
        let warp = self.affine_row(self.cols.clone());
        let mut left = self.cols.end;
        let mut right = self.cols.start;
        for y in rows {
            let (lo, hi) = warp.visible(y);
            if lo < hi {
                // visible is relative to x0 and bounded by x1 - x0.
                left = left.min(warp.x0 + lo);
                right = right.max(warp.x0 + hi);
            }
        }
        (left < right).then_some(left..right)
    }

    fn rows<D: Dot>(&self, top: usize, left: usize, band: &mut [D], width: usize, mix: &impl Mix) {
        // A damage span may cut through a warp. Clip the writable columns
        // only, leaving x0 unchanged for interpolation and seeded blends.
        let cols = self.cols.start.max(left)..self.cols.end.min(left.saturating_add(width));
        if cols.is_empty() {
            return;
        }
        let warp = self.affine_row(cols);
        let first = self.y.start.saturating_sub(top);
        let rows = self.y.end.saturating_sub(top).saturating_sub(first);
        for (i, row) in band.chunks_exact_mut(width).enumerate().skip(first).take(rows) {
            match (&self.bytes, D::bytes(row)) {
                (Some(bytes), Some(row)) => bytes_row(&warp, bytes, top + i, left, row),
                _ => {
                    warp.draw(top + i, row, left, mix);
                }
            }
        }
    }
}

/// [`AffineRow::draw`] of an opaque whole shift on a byte canvas, from the source's bytes where they
/// draw the same.
fn bytes_row(warp: &AffineRow<'_>, bytes: &Bytes, y: usize, left: usize, row: &mut [[u8; 4]]) {
    let Some((cols, from)) = warp.shifted(y) else { return };
    let width = bytes.width as usize;
    let line = from / width;
    let same = &bytes.same[line * width.div_ceil(BLOCK)..];
    let (mut x, mut at) = (cols.start, from - line * width);
    while x < cols.end {
        // (blocks alike are drawn together)
        let alike = same[at / BLOCK];
        let mut end = (at / BLOCK + 1) * BLOCK;
        while end - at < cols.end - x && same[end / BLOCK] == alike {
            end += BLOCK;
        }
        let n = (end - at).min(cols.end - x);
        let src = line * width + at;
        let dst = &mut row[x - left..x - left + n];
        if alike {
            over_bytes(dst, &bytes.px[src..src + n]);
        } else {
            over_row(dst, &warp.img.data[src..src + n], 1.0, None);
        }
        x += n;
        at += n;
    }
}

/// Draws `warps`, planned for `dst`'s size, one over the other. The result is that of drawing each
/// of them on all of `dst` in turn; but a row is finished before the next ones are begun, so `dst`
/// goes through memory once instead of once for each warp.
pub fn draw_warps<S: AsRef<Image> + Sync>(dst: &mut Image, warps: &[Warp<S>]) {
    draw_warps_at(dst, (0, 0), warps);
}

/// Composite onto an existing window of a larger canvas. Keep the original
/// coordinates for interpolation and dissolve noise across successive draws.
pub fn draw_warps_at<S: AsRef<Image> + Sync>(dst: &mut Image, (x, y): (u32, u32), warps: &[Warp<S>]) {
    draw_bands(&mut dst.data, dst.width as usize, (x as usize, y as usize), warps, |_| ());
}

/// [`draw_warps`] on a canvas of bytes, `width` to a row, for warps that all draw them
/// ([`Warp::draws_bytes`]). With `to`, the canvas becomes the bytes of the image it was.
pub fn draw_warps_bytes<S: AsRef<Image> + Sync>(dst: &mut [[u8; 4]], width: u32, warps: &[Warp<S>], to: Option<Pack>) {
    draw_warps_bytes_at(dst, width, (0, 0), warps, to);
}

/// Like [`draw_warps_at`] for byte-quantized layers. Only convert with
/// `to` on the final pass, since later layers need premultiplied bytes.
pub fn draw_warps_bytes_at<S: AsRef<Image> + Sync>(dst: &mut [[u8; 4]], width: u32, (x, y): (u32, u32), warps: &[Warp<S>], to: Option<Pack>) {
    draw_bands(dst, width as usize, (x as usize, y as usize), warps, |band| {
        if let Some(to) = to {
            to.convert(band);
        }
    });
}

/// Finish a deferred stack on transparent black directly into a crop. The
/// sampling origin (warp.x) and dissolve coordinates stay in canvas space.
/// Only the writable columns and the destination addresses change.
pub fn draw_warps_region<S: AsRef<Image> + Sync>(mut warps: Vec<Warp<S>>, (x, y): (u32, u32), (width, height): (u32, u32)) -> Image {
    let (left, top) = (x as usize, y as usize);
    let right = left.saturating_add(width as usize);
    let bytes = warps.iter().all(Warp::draws_bytes);
    warps.retain_mut(|warp| {
        warp.cols.start = warp.cols.start.max(left);
        warp.cols.end = warp.cols.end.min(right);
        !warp.cols.is_empty() && warp.y.start < top.saturating_add(height as usize) && top < warp.y.end
    });
    if warps.is_empty() {
        return Image::new(width, height);
    }
    if bytes {
        let mut px = vec![[0; 4]; width as usize * height as usize];
        draw_bands(&mut px, width as usize, (left, top), &warps, |_| ());
        let data = px.into_par_iter().with_min_len(4096).map(crate::expand_u8).collect();
        Image { width, height, data }
    } else {
        let mut out = Image::new(width, height);
        draw_bands(&mut out.data, width as usize, (left, top), &warps, |_| ());
        out
    }
}

/// Draw only the columns that can change in this pair of rows. All warps
/// must draw bytes and belong to the same canvas. Keep the sampling origin
/// and dissolve seed coordinates global. Only destination addresses move.
/// Return the enclosing 4:2:0 cells as luma columns, with two tightly
/// packed rows in scratch. An empty range means both rows are clear.
pub fn draw_byte_pair<S: AsRef<Image>>(warps: &[Warp<S>], top: usize, scratch: &mut Vec<[u8; 4]>) -> std::ops::Range<usize> {
    draw_byte_pair_on(warps, top, [0; 4], scratch)
}

/// Like [`draw_byte_pair`], over a uniform premultiplied byte background.
/// Both rows outside the returned columns retain `fill`.
pub fn draw_byte_pair_on<S: AsRef<Image>>(warps: &[Warp<S>], top: usize, fill: [u8; 4], scratch: &mut Vec<[u8; 4]>) -> std::ops::Range<usize> {
    let active = warps.iter().filter(|warp| warp.y.start < top.saturating_add(2) && top < warp.y.end);
    scratch.clear();
    let Some(cols) = active.clone().filter_map(|warp| warp.pair_columns(top)).reduce(|a, b| a.start.min(b.start)..a.end.max(b.end)) else {
        return 0..0;
    };
    let cells = (cols.start & !1)..cols.end.next_multiple_of(2);
    if !cells.is_empty() {
        scratch.resize(2 * cells.len(), fill);
        for warp in active {
            warp.band(top, cells.start, scratch, cells.len());
        }
    }
    cells
}

/// Draw a clear byte pair as up to two consecutive pairs of tightly packed
/// rows. Group by pair start so no warp is split or drawn twice. A warp
/// crossing the midpoint can close the gap. The canvas width must be even.
pub fn draw_byte_pair_runs<S: AsRef<Image>>(warps: &[Warp<S>], top: usize, width: usize, scratch: &mut Vec<[u8; 4]>) -> [std::ops::Range<usize>; 2] {
    draw_runs(warps, top, width, None, [0..0, 0..0], scratch)
}

/// Include an existing premultiplied background in the two runs. Find
/// occupied blocks on both sides of an even cut so a single changed pixel
/// at either edge does not force a copy of the gap between them.
pub fn draw_byte_pair_runs_over<S: AsRef<Image>>(
    warps: &[Warp<S>],
    top: usize,
    base: &[[u8; 4]],
    fill: [u8; 4],
    scratch: &mut Vec<[u8; 4]>,
) -> [std::ops::Range<usize>; 2] {
    let width = base.len() / 2;
    if width == 0 || !base.len().is_multiple_of(4) {
        scratch.clear();
        return [0..0, 0..0];
    }
    let runs = content_runs(base, fill);
    // Dense pairs already have to visit almost every cell. Avoid a
    // second traversal of the layer stack and a fragmented copy.
    if width - runs[0].len() - runs[1].len() < 64 {
        scratch.clear();
        scratch.extend_from_slice(base);
        draw_byte_pair_over(warps, top, scratch);
        return [0..width, 0..0];
    }
    draw_runs(warps, top, width, Some(base), runs, scratch)
}

/// Borrow both rows without drawing only when no pending layer can write
/// either one. Return the same cell-aligned occupied spans as the draw path.
pub fn borrowed_byte_runs<S: AsRef<Image>>(warps: &[Warp<S>], top: usize, base: &[[u8; 4]], fill: [u8; 4]) -> Option<[std::ops::Range<usize>; 2]> {
    if base.is_empty() || !base.len().is_multiple_of(4) || warps.iter().any(|warp| warp.y.start < top.saturating_add(2) && top < warp.y.end) {
        return None;
    }
    let [left, right] = content_runs(base, fill);
    if !left.is_empty() && !right.is_empty() && right.start - left.end < 128 {
        return Some([left.start..right.end, 0..0]);
    }
    Some([left, right])
}

fn content_runs(base: &[[u8; 4]], fill: [u8; 4]) -> [std::ops::Range<usize>; 2] {
    let width = base.len() / 2;
    let (a, b) = base.split_at(width);
    let cut = (width / 2) & !1;
    let mut runs = [0usize..0, 0..0];
    for (run, half) in runs.iter_mut().zip([0..cut, cut..width]) {
        let occupied = paired_content(&a[half.clone()], &b[half.clone()], fill);
        if !occupied.is_empty() {
            *run = half.start + occupied.start..half.start + occupied.end;
        }
    }
    runs
}

fn draw_runs<S: AsRef<Image>>(
    warps: &[Warp<S>],
    top: usize,
    width: usize,
    base: Option<&[[u8; 4]]>,
    mut runs: [std::ops::Range<usize>; 2],
    scratch: &mut Vec<[u8; 4]>,
) -> [std::ops::Range<usize>; 2] {
    let active = warps.iter().filter(|warp| warp.y.start < top.saturating_add(2) && top < warp.y.end && !warp.cols.is_empty());
    for warp in active.clone() {
        let Some(pair) = warp.pair_columns(top) else { continue };
        let cols = &mut runs[usize::from(pair.start >= width / 2)];
        let start = pair.start & !1;
        cols.start = if cols.start >= cols.end { start } else { cols.start.min(start) };
        cols.end = cols.end.max(pair.end.min(width).next_multiple_of(2));
    }
    scratch.clear();
    let [mut left, mut right] = runs;
    if left.is_empty() && right.is_empty() {
        return [left, right];
    }
    if left.is_empty() {
        std::mem::swap(&mut left, &mut right);
    } else if right.start.saturating_sub(left.end) < 128 {
        // A second matrix dispatch buys little for a short gap.
        left.end = left.end.max(right.end);
        right = 0..0;
    }
    let len = 2 * (left.len() + right.len());
    if let Some(base) = base {
        scratch.reserve(len);
        let (a, b) = base.split_at(width);
        for cols in [&left, &right] {
            scratch.extend_from_slice(&a[cols.clone()]);
            scratch.extend_from_slice(&b[cols.clone()]);
        }
    } else {
        scratch.resize(len, [0; 4]);
    }
    let (a, b) = scratch.split_at_mut(2 * left.len());
    for warp in active {
        // A diagonal can start on the left of the canvas but land entirely
        // on the right here. Only recompute when the box straddles the cut.
        if !right.is_empty()
            && (warp.cols.start >= right.start || (warp.cols.end > right.start && warp.pair_columns(top).is_some_and(|p| p.start >= right.start)))
        {
            warp.band(top, right.start, b, right.len());
        } else {
            warp.band(top, left.start, a, left.len());
        }
    }
    [left, right]
}

/// Enclose all pixels that differ from `fill` in two equal length rows.
/// Stop at the first occupied block on each side. Every skipped block
/// must match on both rows, including a short tail.
pub fn byte_pair_content(pair: &[[u8; 4]], fill: [u8; 4]) -> std::ops::Range<usize> {
    let (a, b) = pair.split_at(pair.len() / 2);
    paired_content(a, b, fill)
}

fn paired_content(a: &[[u8; 4]], b: &[[u8; 4]], fill: [u8; 4]) -> std::ops::Range<usize> {
    const RUN: usize = 16;
    let width = a.len();
    let blank = [fill; RUN];
    let mut changed = a.chunks(RUN).zip(b.chunks(RUN)).enumerate().filter_map(|(i, (top, bottom))| {
        let x = i * RUN;
        let bg = &blank[..top.len()];
        (top != bg || bottom != bg).then_some(x)
    });
    let Some(first) = changed.next() else { return 0..0 };
    let last = changed.next_back().unwrap_or(first);
    first..(last + RUN).min(width)
}

/// Like [`draw_byte_pair_over`], but leave uniform margins in the destination's
/// precomputed fill. Compare the unmodified base before copying or packing.
/// All landing intervals and the two source rows refer to the same even width.
pub fn draw_sparse_byte_pair_over<S: AsRef<Image>>(
    warps: &[Warp<S>],
    top: usize,
    base: &[[u8; 4]],
    fill: [u8; 4],
    scratch: &mut Vec<[u8; 4]>,
) -> std::ops::Range<usize> {
    scratch.clear();
    let width = base.len() / 2;
    if width == 0 || !base.len().is_multiple_of(4) {
        return 0..0;
    }
    let changed = byte_pair_content(base, fill);
    if changed.is_empty() {
        return draw_byte_pair_on(warps, top, fill, scratch);
    }
    // Don't split short pairs or walk the stack twice for small margins.
    // Four omitted blocks save at least 512 bytes of scratch writes.
    if width - changed.len() < 64 {
        scratch.extend_from_slice(base);
        draw_byte_pair_over(warps, top, scratch);
        return 0..width;
    }
    let active = warps.iter().filter(|warp| warp.y.start < top.saturating_add(2) && top < warp.y.end);
    let cols = active.clone().filter_map(|warp| warp.pair_columns(top)).fold(changed, |a, b| a.start.min(b.start)..a.end.max(b.end));
    let cols = (cols.start & !1)..cols.end.min(width).next_multiple_of(2);
    if cols.len() == width {
        scratch.extend_from_slice(base);
    } else {
        let (a, b) = base.split_at(width);
        scratch.extend_from_slice(&a[cols.clone()]);
        scratch.extend_from_slice(&b[cols.clone()]);
    }
    for warp in active {
        warp.band(top, cols.start, scratch, cols.len());
    }
    cols
}

/// Composite deferred byte warps onto two already populated rows, starting
/// at canvas row `top`. As for [`draw_byte_pair`], all warps must draw bytes
/// and each row must span the original canvas width.
pub fn draw_byte_pair_over<S: AsRef<Image>>(warps: &[Warp<S>], top: usize, pair: &mut [[u8; 4]]) {
    let width = pair.len() / 2;
    if width == 0 || !pair.len().is_multiple_of(2) {
        return;
    }
    for warp in warps.iter().filter(|warp| warp.y.start < top.saturating_add(2) && top < warp.y.end) {
        warp.band(top, 0, pair, width);
    }
}

/// Draw deferred byte warps on just the populated span starting at
/// (`left`, `y`). The warp keeps its original canvas sampling coordinates.
pub fn draw_byte_span_over<S: AsRef<Image>>(warps: &[Warp<S>], y: usize, left: usize, span: &mut [[u8; 4]]) {
    let width = span.len();
    if width == 0 {
        return;
    }
    for warp in warps.iter().filter(|warp| warp.y.contains(&y)) {
        warp.band(y, left, span, width);
    }
}

fn draw_bands<D: Dot, S: AsRef<Image> + Sync>(dst: &mut [D], width: usize, (left, y): (usize, usize), warps: &[Warp<S>], done: impl Fn(&mut [D]) + Sync) {
    if width == 0 {
        return;
    }
    dst.par_chunks_mut(width * BAND).enumerate().for_each(|(i, band)| {
        let top = y + i * BAND;
        for warp in warps.iter().filter(|warp| warp.y.start < top + BAND && top < warp.y.end) {
            warp.band(top, left, band, width);
        }
        done(band);
    });
}

/// Where a warp lands.
struct Landing {
    /// Columns of the destination within the warped source's bounds (positions count from the first).
    x: std::ops::Range<usize>,
    /// Rows to draw.
    y: std::ops::Range<usize>,
    /// Columns to draw, within the clip. Positions still count from the first column of the unclipped
    /// area, so a pixel samples the same point whatever the clip.
    cols: std::ops::Range<usize>,
}

impl Landing {
    // A long rotated strip can graze a corner while its box covers the entire
    // canvas. Scan the same conservative row intervals draw() will visit, before
    // the area veto. Never change x, the origin of the floating-point steps.
    fn trim_corner(&mut self, size: (u32, u32), inv: &Mat3, dims: [u32; 2], clip: Option<Rect>) -> bool {
        if self.cols.is_empty() || self.y.is_empty() {
            return false;
        }
        let interior = self.cols.start > 0 && self.cols.end < size.0 as usize && self.y.start > 0 && self.y.end < size.1 as usize;
        // Keep virtual canvases bounded. Falling back here only costs crop area.
        if (interior && clip.is_none()) || (inv.0[0][1] == 0.0 && inv.0[1][0] == 0.0) || self.y.len() > 16_384 {
            return true;
        }
        let interval = |y| {
            let (lo, hi) = visible_span(inv, dims, self.x.clone(), &self.cols, y);
            if lo < hi { [self.x.start + lo, y, self.x.start + hi, y + 1] } else { [0; 4] }
        };
        // Two populated edge rows can already prove no shrink is possible
        // (e.g. rotated, zoomed-in footage). They can never prove a miss.
        let mut bounds = union(interval(self.y.start), interval(self.y.end - 1));
        if bounds == [self.cols.start, self.y.start, self.cols.end, self.y.end] {
            return true;
        }
        for y in self.y.start + 1..self.y.end - 1 {
            bounds = union(bounds, interval(y));
        }
        let [left, top, right, bottom] = bounds;
        self.cols = left..right;
        self.y = top..bottom;
        left < right
    }

    /// `None`: on no pixel.
    fn new((width, height): (u32, u32), src: &Image, m: &Mat3, clip: Option<Rect>) -> Option<Landing> {
        let (w, h) = (width as f64, height as f64);
        let bounds = m.map_rect(&Rect::from_size(src.width as f64, src.height as f64)).inflate(1.0).round_out();
        let area = bounds.intersect(&Rect::from_size(w, h));
        let clipped = clip.map_or(area, |c| area.intersect(&c));
        if clipped.is_empty() {
            return None;
        }
        Some(Landing {
            x: area.x0.max(0.0) as usize..area.x1.min(w) as usize,
            y: clipped.y0.max(0.0) as usize..clipped.y1.min(h) as usize,
            cols: clipped.x0.max(0.0) as usize..clipped.x1.min(w) as usize,
        })
    }
}

fn destination_bounds(size: (u32, u32), clip: Option<Rect>) -> [usize; 4] {
    let (w, h) = (size.0 as f64, size.1 as f64);
    let area = clip.map_or(Rect::from_size(w, h), |c| c.intersect(&Rect::from_size(w, h)));
    let x0 = area.x0.clamp(0.0, w) as usize;
    let x1 = (area.x1.clamp(0.0, w) as usize).max(x0);
    let y0 = area.y0.clamp(0.0, h) as usize;
    let y1 = (area.y1.clamp(0.0, h) as usize).max(y0);
    [x0, y0, x1, y1]
}

/// What a warp that lands on no pixel of `dst` leaves there. A stencil clears what lies below it
/// (the layer covers nothing, so nothing shows through), inside `clip` when one is set, so it
/// changes the whole destination (`None`); any other mode keeps the destination.
fn miss(dst: &mut Image, mode: BlendMode, clip: Option<Rect>) -> Option<[u32; 4]> {
    if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) {
        let [x0, y0, x1, y1] = destination_bounds((dst.width, dst.height), clip);
        let stride = dst.width as usize;
        dst.data.par_chunks_mut(stride.max(1)).enumerate().skip(y0).take(y1.saturating_sub(y0)).for_each(|(_, row)| {
            row[x0..x1].fill([0.0; 4]);
        });
        return None;
    }
    Some([0; 4])
}

fn composite_warp_impl(
    dst: &mut Image,
    source: &mut WarpSource<'_>,
    m: &Mat3,
    opts: &WarpOpts,
    allow_fast: bool,
    accumulate: Option<f32>,
    quantize: Option<f32>,
) -> Option<[u32; 4]> {
    if dst.is_empty() || opts.opacity <= 0.0 {
        return Some([0; 4]);
    }
    let src = source.src;
    if src.is_empty() {
        return miss(dst, opts.mode, opts.clip);
    }
    let Some(mut inv) = m.inverse() else { return miss(dst, opts.mode, opts.clip) };
    let Some(Landing { x, y, cols }) = Landing::new((dst.width, dst.height), src, m, opts.clip) else { return miss(dst, opts.mode, opts.clip) };
    let (x0, x1, y0, y1) = (x.start, x.end, y.start, y.end);
    let (img, tiles) = source.level(m, &mut inv);
    let affine = inv.is_affine();
    let mode = opts.mode;
    let op = opts.opacity;
    let changed = |r: [usize; 4]| Some(r.map(|v| v.min(u32::MAX as usize) as u32));
    if let Some(k) = accumulate
        && affine
    {
        let r = affine_rows(
            dst,
            img,
            tiles,
            &inv,
            AffineRows { sampling: opts.sampling, opacity: 1.0, quantize: None, bounds: [x0, x1, y0, y1], cols: cols.clone() },
            &Each(|d: Px, s: Px, _, _| [d[0] + s[0] * k, d[1] + s[1] * k, d[2] + s[2] * k, d[3] + s[3] * k]),
        );
        return changed(r);
    }
    if allow_fast && affine && !mode.is_stencil() {
        let r = match mode {
            BlendMode::Normal => affine_rows(
                dst,
                img,
                tiles,
                &inv,
                AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1], cols: cols.clone() },
                &Over,
            ),
            BlendMode::Dissolve | BlendMode::DancingDissolve => {
                let seed = opts.seed;
                affine_rows(
                    dst,
                    img,
                    tiles,
                    &inv,
                    AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1], cols: cols.clone() },
                    &Each(|d, s, x, y| blend_pixel(mode, d, s, hash_noise(x, y, seed))),
                )
            }
            _ => affine_rows(
                dst,
                img,
                tiles,
                &inv,
                AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1], cols: cols.clone() },
                &Each(|d, s, _, _| blend_pixel(mode, d, s, 0.5)),
            ),
        };
        return changed(r);
    }
    sampled_rows_at(dst, (0, 0), img, &inv, Landing { x, y, cols }, opts);
    None
}

// Only storage is local. In particular, the affine additions before the clip
// must still happen in order, even when the row starts outside the tile.
fn sampled_rows_at(dst: &mut Image, (ox, oy): (usize, usize), img: &Image, inv: &Mat3, at: Landing, opts: &WarpOpts) {
    let Landing { x, y, cols } = at;
    let (x0, y0, y1) = (x.start, y.start, y.end);
    let (mode, op) = (opts.mode, opts.opacity);
    let affine = inv.is_affine();
    let w = dst.width as usize;
    dst.data.par_chunks_mut(w).enumerate().skip(y0 - oy).take(y1 - y0).for_each(|(i, row)| {
        let y = i + oy;
        let fy = y as f64 + 0.5;
        let mut sp = inv.apply(vec2(x0 as f64 + 0.5, fy));
        let step = inv.apply_vec(vec2(1.0, 0.0));
        for x in x0..cols.end {
            let p = if affine {
                let p = sp;
                sp += step;
                p
            } else {
                inv.apply(vec2(x as f64 + 0.5, fy))
            };
            if !cols.contains(&x) {
                continue;
            }
            if p.x < -1.0 || p.y < -1.0 || p.x > img.width as f64 + 1.0 || p.y > img.height as f64 + 1.0 {
                if mode.is_stencil() {
                    row[x - ox] = blend_pixel(mode, row[x - ox], [0.0; 4], 0.5);
                }
                continue;
            }
            let mut s = match opts.sampling {
                Sampling::Nearest => img.get(p.x.floor() as i64, p.y.floor() as i64),
                Sampling::Bilinear => img.sample_bilinear(p.x, p.y),
                Sampling::Bicubic => img.sample_bicubic(p.x, p.y),
            };
            if s[3] <= 0.0 && !mode.is_stencil() {
                continue;
            }
            if op < 1.0 {
                for c in s.iter_mut() {
                    *c *= op;
                }
            }
            let n = if matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve) { hash_noise(x as u32, y as u32, opts.seed) } else { 0.5 };
            row[x - ox] = blend_pixel(mode, row[x - ox], s, n);
        }
    });
    // A static stencil clears the exterior of the layer within the same
    // destination window. Do not scan or overwrite unrelated canvas pixels.
    if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) {
        let size = (ox as u32 + dst.width, oy as u32 + dst.height);
        let [left, top, right, bottom] = destination_bounds(size, opts.clip);
        let (left, right) = (left - ox, right - ox);
        dst.data.par_chunks_mut(w).enumerate().skip(top - oy).take(bottom - top).for_each(|(i, row)| {
            if i + oy < y0 || i + oy >= y1 {
                row[left..right].fill([0.0; 4]);
            } else {
                row[left..cols.start - ox].fill([0.0; 4]);
                row[cols.end - ox..right].fill([0.0; 4]);
            }
        });
    }
}

/// Resize with bilinear filtering (box pre-filter when shrinking).
pub fn resample(src: &Image, w: u32, h: u32) -> Image {
    let mut out = Image::new(w, h);
    if src.is_empty() || w == 0 || h == 0 {
        return out;
    }
    let m = Mat3::scale(vec2(w as f64 / src.width as f64, h as f64 / src.height as f64));
    composite_warp(&mut out, src, &m, &WarpOpts::default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_vertical_rows_can_enter_the_filter_at_the_far_edge() {
        let n = 4097;
        for (origin, step) in [(-1.0 - 2e-9, 8e-13), (18.0 + 2e-9, -8e-13)] {
            let (lo, hi) = span(origin, step, -1.0, 18.0, n);
            for i in 0..n {
                let p = origin + step * i as f64;
                if (-1.0..=18.0).contains(&p) {
                    assert!((lo..hi).contains(&i), "lost column {i} at {p}");
                }
            }
            let (lo, hi) = span(origin, -step, -1.0, 18.0, n);
            assert!(lo >= hi, "a row moving away never enters");
        }
    }

    #[test]
    fn saturated_inverse_translations_miss_without_wrapping_into_a_crop() {
        let img = Image::new(19, 11);
        for (dx, dy) in [(0.0, 1e30), (0.0, -1e30), (1e30, 0.0), (-1e30, 0.0)] {
            let inv = Mat3::translate(vec2(dx, dy));
            let row = AffineRow {
                window: None,
                img: &img,
                clear: None,
                inv: &inv,
                sampling: Sampling::Nearest,
                opacity: 1.0,
                levels: None,
                x0: 1,
                x1: 17,
                cols: 3..15,
            };
            assert!(row.shifted(7).is_none());
        }
    }

    #[test]
    fn identity_warp_copies() {
        let mut src = Image::new(4, 4);
        src.set(1, 2, [0.5, 0.5, 0.5, 1.0]);
        let mut dst = Image::new(4, 4);
        composite_warp(&mut dst, &src, &Mat3::IDENTITY, &WarpOpts::default());
        assert_eq!(dst.get(1, 2), [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(dst.get(0, 0), [0.0; 4]);
    }

    #[test]
    fn translate_by_integer() {
        let mut src = Image::new(4, 4);
        src.set(0, 0, [1.0; 4]);
        let mut dst = Image::new(8, 8);
        composite_warp(&mut dst, &src, &Mat3::translate(vec2(3.0, 2.0)), &WarpOpts::default());
        assert_eq!(dst.get(3, 2), [1.0; 4]);
    }

    #[test]
    fn a_stencil_whose_source_misses_the_canvas_clears_it() {
        let mut src = Image::new(4, 4);
        src.set(0, 0, [1.0; 4]);
        let off = Mat3::translate(vec2(-100.0, -100.0));
        let mut kept = Image::new(8, 8);
        kept.set(5, 5, [0.5, 0.5, 0.5, 1.0]);
        composite_warp(&mut kept, &src, &off, &WarpOpts::default());
        assert_eq!(kept.get(5, 5), [0.5, 0.5, 0.5, 1.0], "a Normal layer that misses the canvas leaves it");
        let mut cleared = Image::new(8, 8);
        cleared.set(5, 5, [0.5, 0.5, 0.5, 1.0]);
        let stencil = WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() };
        composite_warp(&mut cleared, &src, &off, &stencil);
        assert_eq!(cleared.get(5, 5), [0.0; 4], "a stencil that misses the canvas covers nothing");
    }

    #[test]
    fn bicubic_ringing_stays_a_valid_premultiplied_pixel() {
        // Three opaque pixels then a transparent one: Catmull-Rom rings to 17/16 at the edge.
        let mut img = Image::new(4, 1);
        for x in 0..3 {
            img.set(x, 0, [1.0; 4]);
        }
        let p = img.sample_bicubic(2.0, 0.5);
        assert!(p[3] <= 1.0 && p[3] > 0.0, "coverage {p:?}");
        assert!(p[0] <= p[3], "colour above coverage {p:?}");
        // An HDR edge keeps its straight colour: coverage scales back to 1, colour does not
        // clamp to alpha.
        for x in 0..3 {
            img.set(x, 0, [2.0, 2.0, 2.0, 1.0]);
        }
        let p = img.sample_bicubic(2.0, 0.5);
        assert!((p[3] - 1.0).abs() < 1e-6 && (p[0] - 2.0).abs() < 1e-6, "HDR edge {p:?}");
    }

    fn test_image(w: u32, h: u32, seed: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let a = if (x + y) % 7 == 0 { 0.0 } else { hash_noise(x, y, seed) };
                img.set(x, y, [hash_noise(x, y, seed + 1) * a, hash_noise(x, y, seed + 2) * a, hash_noise(x, y, seed + 3) * a, a]);
            }
        }
        img
    }

    /// The fast affine path equals the reference per-pixel path (modes, filters, transforms).
    #[test]
    fn fast_path_matches_reference() {
        let src = test_image(37, 23, 5);
        let mats = [
            Mat3::IDENTITY,
            Mat3::translate(vec2(5.0, -3.0)),
            Mat3::translate(vec2(-40.0, 2.0)),
            Mat3::translate(vec2(3.25, 7.5)),
            Mat3::translate(vec2(20.0, 10.0)) * Mat3::rotate_deg(23.0) * Mat3::scale(vec2(1.3, 0.8)),
            Mat3::translate(vec2(30.0, 5.0)) * Mat3::rotate_deg(-120.0) * Mat3::scale(vec2(0.7, 0.7)),
            Mat3::translate(vec2(10.0, 10.0)) * Mat3::scale(vec2(-1.0, 1.0)),
            Mat3::scale(vec2(0.3, 0.3)),
        ];
        let modes = [BlendMode::Normal, BlendMode::Multiply, BlendMode::Dissolve];
        for (mi, m) in mats.iter().enumerate() {
            for mode in modes {
                for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
                    for opacity in [1.0, 0.6] {
                        let opts = WarpOpts { sampling, opacity, mode, seed: 9, clip: None };
                        let mut a = test_image(48, 40, 77);
                        let mut b = a.clone();
                        composite_warp(&mut a, &src, m, &opts);
                        composite_warp_reference(&mut b, &src, m, &opts);
                        for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
                            for c in 0..4 {
                                assert!((p[c] - q[c]).abs() < 1e-4, "mat {mi} {mode:?} {sampling:?} op {opacity} px {i}: {p:?} vs {q:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A mostly transparent source: a thin ring with a few stray pixels (one with negative zero alpha).
    fn sparse_image(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, w.min(h) as f32 * 0.4);
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) - r).abs();
                if d < 1.5 {
                    let a = 1.0 - d / 1.5;
                    img.set(x, y, [0.2 * a, 0.6 * a, a, a]);
                }
            }
        }
        img.set(3, 2, [0.5, 0.5, 0.5, 0.5]);
        img.set(w - 1, h - 1, [1.0; 4]);
        img.set(w / 2, 1, [0.0, 0.0, 0.0, -0.0]);
        img
    }

    #[test]
    fn cubic_tiles_keep_both_outer_taps_after_a_bilinear_draw() {
        // A pair of negative Catmull-Rom lobes gives positive coverage.
        // Each corner sits just outside the corresponding bilinear tile.
        let side = TILE as u32;
        for (x, px) in [(side - 1, side + 1), (2 * side + 1, 2 * side)] {
            for (y, py) in [(side - 1, side + 1), (2 * side + 1, 2 * side)] {
                let mut img = Image::new(9 * side + 1, 5 * side + 1);
                img.set(x, y, [1e-8; 4]);
                let mut source = WarpSource::new(&img);
                let mut dst = Image::new(img.width, img.height);
                let m = Mat3::translate(vec2(-0.5, -0.5));
                source.accumulate(&mut dst, &m, Sampling::Bilinear, 1.0);
                assert!(source.clear.as_ref().unwrap().is_clear(&img, TILE, TILE));
                // Make the first sample in each row start in the tile under test.
                let start = f64::from(side);
                let clip = Rect::new(start, start, start * 6.0, start * 4.0);
                let (crop, ox, oy) = source.isolated_shutter_window((img.width, img.height), &[m, m], Sampling::Bicubic, 1.0, Some(clip)).unwrap();
                let expected = img.sample_bicubic(f64::from(px), f64::from(py));
                assert!(expected[3] > 0.0 && expected[3] < 1e-8);
                assert_eq!(crop.get(i64::from(px - 1 - ox), i64::from(py - 1 - oy)), expected);
            }
        }
    }

    #[test]
    fn cubic_shutter_skips_clear_interiors_at_each_scale_without_losing_blur() {
        let img = crate::gaussian_blur(&sparse_image(417, 261), 2.25, 2.25, false);
        let poses = [
            Mat3::translate(vec2(53.75, -8.5)) * Mat3::rotate_deg(17.0),
            Mat3::translate(vec2(337.5, 81.25)) * Mat3::rotate_deg(-13.0) * Mat3::scale(vec2(-0.35, 0.35)),
            Mat3::translate(vec2(-1000.0, 0.0)),
        ];
        let size = (433, 307);
        let opts = WarpOpts { sampling: Sampling::Bicubic, ..Default::default() };
        let mut source = WarpSource::new(&img);
        let mut plan = source.plan_shutter(size, &poses, opts.sampling, None).unwrap();
        for pose in &mut plan.poses {
            pose.skip_clear = false;
        }
        let mut full = Image::new(size.0, size.1);
        source.draw_shutter(&mut full, (0, 0), plan, &opts, None);
        let clip = Rect::new(41.0, 17.0, 411.0, 257.0);
        let (crop, x, y) = source.isolated_shutter_window(size, &poses, opts.sampling, 1.0, Some(clip)).unwrap();
        let expected = full.crop(i64::from(x), i64::from(y), crop.width, crop.height);
        assert!(expected.data.iter().any(|p| p[3] > 0.0));
        assert!(crop.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
        for level in [source.clear.as_ref(), source.reduced[0].1.as_ref()] {
            assert!(level.unwrap().tiles.iter().any(|v| v.load(Ordering::Relaxed) == CLEAR));
        }
    }

    #[test]
    fn clear_tiles_hold_only_transparent_taps() {
        let img = sparse_image(150, 97);
        let clear = ClearTiles::new(&img);
        let mut skipped = 0;
        for y in 0..img.height as usize - 1 {
            for x in 0..img.width as usize - 1 {
                if clear.is_clear(&img, x, y) {
                    skipped += 1;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        assert_eq!(img.get(x as i64 + dx, y as i64 + dy)[3], 0.0, "tap ({}, {}) of a clear tile", x as i64 + dx, y as i64 + dy);
                    }
                }
            }
        }
        assert!(skipped > 100 * 70, "the ring's empty middle is skipped: {skipped}");
    }

    /// Large clear squares are stepped over without losing what lies around them, whichever way the
    /// rows run across the source.
    #[test]
    fn a_thin_ring_is_drawn_whole_around_its_large_clear_middle() {
        let src = sparse_image(420, 390);
        for (angle, scale) in [(0.0, 1.0), (31.0, 1.0), (90.0, 1.0), (180.0, 0.9), (-77.0, 1.7)] {
            let centre = vec2(210.0, 195.0);
            let m = Mat3::translate(centre + vec2(0.5, 0.25))
                * Mat3::rotate_deg(angle)
                * Mat3::scale(vec2(scale, scale))
                * Mat3::translate(vec2(-centre.x, -centre.y));
            let (mut got, mut want) = (Image::new(420, 390), Image::new(420, 390));
            composite_warp(&mut got, &src, &m, &WarpOpts::default());
            composite_warp_reference(&mut want, &src, &m, &WarpOpts::default());
            let differ = got.data.iter().zip(&want.data).position(|(a, b)| (0..4).any(|c| (a[c] - b[c]).abs() > 1e-4));
            assert_eq!(differ, None, "turned {angle}, scaled {scale}");
            assert!(want.data.iter().any(|p| p[3] > 0.5));
        }
    }

    #[test]
    fn nearly_parallel_spans_keep_edge_crossings_in_both_directions() {
        let n = 4097;
        for (p0, step) in [(-1.0 - 2e-9, 9e-13), (18.0 + 2e-9, -9e-13)] {
            let (lo, hi) = span(p0, step, -1.0, 18.0, n);
            let hits = (0..n).filter(|i| (-1.0..=18.0).contains(&(p0 + step * *i as f64)));
            assert!(hits.clone().next().is_some());
            for i in hits {
                assert!((lo..hi).contains(&i));
            }
        }
    }

    #[test]
    fn a_finite_transform_with_an_overflowed_inverse_declines_isolation() {
        let src = test_image(3, 5, 9);
        let m = Mat3([[1.0, 1e155, -1e155], [0.0, 1e155, -1e155], [0.0, 0.0, 1.0]]);
        let mut source = WarpSource::new(&src);
        assert!(source.isolated((17, 13), &[Mat3::IDENTITY, m], &WarpOpts::default()).is_none());
    }

    #[test]
    fn rows_far_off_the_source_draw_nothing() {
        let src = Image { width: 2, height: 2, data: vec![[1.0; 4]; 4] };
        let far = 66f64.exp2();
        let m = Mat3([[1.0 / far, 0.0, 0.0], [0.0, far, -far], [0.0, 0.0, 1.0]]);
        let (mut got, mut want) = (Image::new(2, 2), Image::new(2, 2));
        composite_warp(&mut got, &src, &m, &WarpOpts::default());
        composite_warp_reference(&mut want, &src, &m, &WarpOpts::default());
        assert_eq!(got.data, want.data);
    }

    /// Warps drawn together leave the bits they leave one after the other.
    #[test]
    fn warps_drawn_together_match_one_after_the_other() {
        let (thin, small) = (sparse_image(150, 97), sparse_image(40, 200));
        let full = {
            let mut img = sparse_image(170, 130);
            img.data.iter_mut().enumerate().for_each(|(i, p)| *p = [p[0].max(i as f32 / 40_000.0), p[1], p[2], 1.0]);
            img
        };
        let turned = Mat3::translate(vec2(80.0, 60.0)) * Mat3::rotate_deg(33.0) * Mat3::scale(vec2(1.1, 0.8)) * Mat3::translate(vec2(-70.0, -45.0));
        let shrunk = Mat3::translate(vec2(5.5, 3.0)) * Mat3::scale(vec2(0.3, 0.3));
        let clip = Some(Rect::new(20.0, 10.0, 121.0, 77.0));
        let warps = [
            (&full, Mat3::IDENTITY, WarpOpts::default(), Some(255.0)),
            (&thin, turned, WarpOpts::default(), Some(255.0)),
            (&thin, turned, WarpOpts { mode: BlendMode::Add, opacity: 0.55, clip, ..Default::default() }, Some(255.0)),
            (&small, Mat3::translate(vec2(-9.0, -30.0)), WarpOpts { mode: BlendMode::Dissolve, opacity: 0.4, seed: 7, ..Default::default() }, None),
            (&full, shrunk, WarpOpts { sampling: Sampling::Bicubic, mode: BlendMode::Multiply, ..Default::default() }, Some(32768.0)),
            (&thin, Mat3::translate(vec2(1e4, 0.0)), WarpOpts::default(), None),
            (&small, turned, WarpOpts { sampling: Sampling::Nearest, ..Default::default() }, None),
        ];
        let mut want = Image::new(160, 110);
        let mut later = Vec::new();
        // (what one of them learns of its source is known to the next)
        let tiles = [&full, &thin, &small].map(|img| Arc::new(ClearTiles::new(img)));
        for (src, m, opts, quantize) in &warps {
            composite_warp_changed(&mut want, src, m, opts, *quantize);
            let seen = || tiles.iter().find(|t| t.size == (src.width, src.height)).cloned();
            match Warp::plan((160, 110), Borrowed(src), Known { bytes: || None, clear: seen }, m, opts, *quantize) {
                Planned::Later(warp) => later.push(*warp),
                Planned::Nothing => assert!(m.0[0][2] > 1e3),
                Planned::Now(_) => panic!("an affine warp can wait"),
            }
        }
        let mut got = Image::new(160, 110);
        draw_warps(&mut got, &later);
        let bits = |img: &Image| img.data.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
        assert!(bits(&got) == bits(&want));
        let part = draw_warps_region(later, (13, 7), (89, 57));
        assert_eq!(bits(&part), bits(&want.crop(13, 7, 89, 57)));
        // Scaled to zero, a layer draws nothing and need not be drawn at once.
        for flat in [Mat3::scale(vec2(0.0, 1.0)), turned * Mat3::scale(vec2(1.0, 0.0))] {
            for mode in [BlendMode::Normal, BlendMode::Add, BlendMode::Dissolve] {
                let opts = WarpOpts { mode, ..Default::default() };
                let mut same = want.clone();
                composite_warp_changed(&mut same, &thin, &flat, &opts, Some(255.0));
                assert!(bits(&same) == bits(&want));
                let plan = Warp::plan((160, 110), Borrowed(&thin), Known { bytes: || None, clear: || None }, &flat, &opts, Some(255.0));
                assert!(matches!(plan, Planned::Nothing));
            }
        }
        // What can't wait says so.
        let stencil = WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() };
        let flat = Mat3::scale(vec2(0.0, 1.0));
        assert!(matches!(Warp::plan((160, 110), Borrowed(&thin), Known { bytes: || None, clear: || None }, &flat, &stencil, None), Planned::Now(_)));
        assert!(matches!(Warp::plan((160, 110), Borrowed(&thin), Known { bytes: || None, clear: || None }, &turned, &stencil, None), Planned::Now(_)));
    }

    /// On a canvas of bytes, from float sources and from bytes, 8 bpc warps draw what they draw on a
    /// float one; and the bytes made of it are the image's.
    #[test]
    fn byte_canvases_match_float_ones() {
        let edges = sparse_image(150, 97);
        let mut whole = sparse_image(131, 90);
        whole.quantize(255.0);
        let mut mixed = sparse_image(170, 130);
        mixed.data.iter_mut().enumerate().for_each(|(i, p)| {
            if i % 170 < 90 {
                *p = [0.3, 0.71, i as f32 / 40_000.0, 1.0];
            }
        });
        let turned = Mat3::translate(vec2(80.0, 60.0)) * Mat3::rotate_deg(33.0) * Mat3::translate(vec2(-70.0, -45.0));
        let shift = |x, y| Mat3::translate(vec2(x, y));
        let clip = Some(Rect::new(20.0, 10.0, 121.0, 77.0));
        let warps = [
            (&mixed, shift(-7.0, 2.0), WarpOpts::default()),
            (&whole, shift(33.0, -5.0), WarpOpts::default()),
            (&edges, turned, WarpOpts { opacity: 0.55, ..Default::default() }),
            (&whole, shift(-3.0, 40.0), WarpOpts { clip, ..Default::default() }),
            (&mixed, shift(11.0, 9.0), WarpOpts { mode: BlendMode::Screen, ..Default::default() }),
            (&edges, shift(5.0, 60.0), WarpOpts { sampling: Sampling::Bicubic, ..Default::default() }),
        ];
        let same = Bytes::new(&mixed).unwrap().same;
        assert!(same.contains(&true) && same.contains(&false), "both kinds of blocks are drawn");
        let mut want = Image::new(160, 110);
        let mut later = Vec::new();
        for (src, m, opts) in &warps {
            composite_warp_changed(&mut want, src, m, opts, Some(255.0));
            let bytes = Bytes::new(src).map(Arc::new);
            let Planned::Later(warp) = Warp::plan((160, 110), Borrowed(src), Known { bytes: || bytes, clear: || None }, m, opts, Some(255.0)) else {
                panic!("it can wait")
            };
            later.push(*warp);
        }
        let mut got = vec![[0; 4]; 160 * 110];
        draw_warps_bytes(&mut got, 160, &later[..3], None);
        draw_warps_bytes(&mut got, 160, &later[3..], None);
        assert!(got.iter().map(|p| crate::expand_u8(*p)).eq(want.data.iter().copied()));
        for (y, row) in got.chunks_exact(160).enumerate() {
            let mut span = [[0; 4]; 57];
            draw_byte_span_over(&later, y, 39, &mut span);
            assert_eq!(span.as_slice(), &row[39..96]);
        }
        let mut scratch = Vec::new();
        for (pair, expected) in got.chunks_exact(320).enumerate() {
            let cols = draw_byte_pair(&later, pair * 2, &mut scratch);
            let mut pair_pixels = [[0; 4]; 320];
            for (dst, src) in pair_pixels.chunks_exact_mut(160).zip(scratch.chunks_exact(cols.len().max(1))) {
                dst[cols.clone()].copy_from_slice(src);
            }
            assert_eq!(pair_pixels.as_slice(), expected);
        }
        for to in [Pack::Straight, Pack::Premultiplied, Pack::Alpha, Pack::Over([0.2, 0.4, 0.9]), Pack::Over([f32::INFINITY, 0.0, 0.0])] {
            let mut packed = vec![[0; 4]; 160 * 110];
            draw_warps_bytes(&mut packed, 160, &later, Some(to));
            assert!(packed.as_flattened() == want.packed(to));
        }
        let part = draw_warps_region(later, (43, 19), (117, 91));
        assert_eq!(part, want.crop(43, 19, 117, 91));
    }

    #[test]
    fn rotated_byte_pairs_cover_both_rows_without_packing_the_landing_rectangle() {
        let src = test_image(513, 7, 43);
        let fill = [21, 31, 41, 111];
        let mut scratch = Vec::new();
        for (sampling, angle, scale, mode) in [
            (Sampling::Nearest, 31.0, 1.0_f64, BlendMode::Normal),
            (Sampling::Bilinear, -31.0, -1.0, BlendMode::Dissolve),
            (Sampling::Bicubic, 44.0, 0.375, BlendMode::Screen),
            (Sampling::Bilinear, 40.0, 1.0, BlendMode::Normal),
        ] {
            let matrix =
                Mat3::translate(vec2(257.25, 159.5)) * Mat3::rotate_deg(angle) * Mat3::scale(vec2(scale, scale.abs())) * Mat3::translate(vec2(-256.5, -3.5));
            let opts = WarpOpts { sampling, mode, clip: Some(Rect::new(13.0, 7.0, 491.0, 319.0)), seed: 53, opacity: 0.87 };
            let known = Known { bytes: || None, clear: || None };
            let Planned::Later(warp) = Warp::plan((512, 319), Borrowed(&src), known, &matrix, &opts, Some(255.0)) else {
                panic!("expected deferred placement")
            };
            let layers = [*warp];
            for populated in [false, true] {
                let mut base = vec![fill; 512 * 319];
                if populated {
                    for row in base.chunks_exact_mut(512) {
                        row[103][1] += 1;
                    }
                }
                let mut expected = base.clone();
                draw_warps_bytes(&mut expected, 512, &layers, None);
                assert!(expected != base);
                if angle == 40.0 {
                    // Exercise a real last scan line with no partner.
                    assert_ne!(&expected[318 * 512..], &base[318 * 512..]);
                }
                // The synthetic last row is clear padding for the odd canvas.
                base.resize(512 * 320, fill);
                expected.resize(512 * 320, fill);
                for (i, pair) in base.chunks_exact(1024).enumerate().rev() {
                    let cols = draw_sparse_byte_pair_over(&layers, 2 * i, pair, fill, &mut scratch);
                    assert!(cols.start.is_multiple_of(2) && cols.end.is_multiple_of(2));
                    assert_eq!(scratch.len(), 2 * cols.len());
                    if !populated && i == 80 && scale.abs() == 1.0 {
                        assert!(!cols.is_empty() && cols.len() * 10 < layers[0].cols.len());
                    }
                    let mut rebuilt = [fill; 1024];
                    for (dst, row) in rebuilt.chunks_exact_mut(512).zip(scratch.chunks_exact(cols.len().max(1))) {
                        dst[cols.clone()].copy_from_slice(row);
                    }
                    assert!(rebuilt.as_slice() == &expected[i * 1024..][..1024], "pair {i}, {sampling:?}, base {populated}");
                }
            }
        }
    }

    #[test]
    fn a_diagonal_crossing_the_canvas_can_occupy_only_the_right_run() {
        let stripe = Image::filled(513, 7, [0.25, 0.0, 0.5, 0.75]);
        let marker = Image::filled(13, 17, [0.0, 0.5, 0.0, 0.5]);
        let diagonal = Mat3::translate(vec2(257.5, 159.5)) * Mat3::rotate_deg(31.0) * Mat3::translate(vec2(-256.5, -3.5));
        let mut layers = Vec::new();
        for (src, m) in [(&stripe, diagonal), (&marker, Mat3::translate(vec2(15.5, 245.0)))] {
            let known = Known { bytes: || None, clear: || None };
            let Planned::Later(warp) = Warp::plan((514, 320), Borrowed(src), known, &m, &WarpOpts::default(), Some(255.0)) else {
                panic!("expected deferred placement")
            };
            layers.push(*warp);
        }
        let mut expected = vec![[0; 4]; 514 * 320];
        draw_warps_bytes(&mut expected, 514, &layers, None);
        let mut scratch = Vec::new();
        let [a, b] = draw_byte_pair_runs(&layers, 248, 514, &mut scratch);
        assert!(!a.is_empty() && !b.is_empty() && a.end < b.start && layers[0].cols.start < b.start);
        let (left, right) = scratch.split_at(2 * a.len());
        let mut rebuilt = [[0; 4]; 1028];
        for (cols, pixels) in [(a, left), (b, right)] {
            assert!(pixels.iter().any(|p| p[3] != 0));
            for (dst, row) in rebuilt.chunks_exact_mut(514).zip(pixels.chunks_exact(cols.len())) {
                dst[cols.clone()].copy_from_slice(row);
            }
        }
        assert!(rebuilt.as_slice() == &expected[248 * 514..250 * 514]);
    }

    #[test]
    fn separated_copy_and_dissolve_keep_global_coordinates_and_layer_order() {
        let mut src = sparse_image(37, 17);
        src.quantize(255.0);
        let mut scratch = Vec::new();
        // Opposite edges, overlapping the midpoint, and a short clear gap.
        for (x, other, split) in [(-3.0, 463.25, true), (241.0, 261.25, false), (188.0, 296.25, false)] {
            let mut layers = Vec::new();
            for (x, y, mode) in [(other, 1.5, BlendMode::Dissolve), (x, 7.0, BlendMode::Normal), (other + 9.0, 6.0, BlendMode::Screen)] {
                let matrix = Mat3::translate(vec2(x, y));
                let opts = WarpOpts { mode, seed: 47, ..Default::default() };
                let known = Known { bytes: || Bytes::new(&src).map(Arc::new), clear: || None };
                let Planned::Later(warp) = Warp::plan((514, 32), Borrowed(&src), known, &matrix, &opts, Some(255.0)) else {
                    panic!("expected deferred placement")
                };
                layers.push(*warp);
            }
            let mut reference = vec![[0; 4]; 514 * 32];
            draw_warps_bytes(&mut reference, 514, &layers, None);
            let mut separated = false;
            for (pair, expected) in reference.chunks_exact(1028).enumerate() {
                let [a, b] = draw_byte_pair_runs(&layers, 2 * pair, 514, &mut scratch);
                if !b.is_empty() {
                    assert!(a.end < b.start);
                    separated = true;
                }
                let (left, right) = scratch.split_at(2 * a.len());
                let mut restored = [[0; 4]; 1028];
                for (cols, pixels) in [(a, left), (b, right)] {
                    assert_eq!(pixels.len(), 2 * cols.len());
                    for (dst, row) in restored.chunks_exact_mut(514).zip(pixels.chunks_exact(cols.len().max(1))) {
                        dst[cols.clone()].copy_from_slice(row);
                    }
                }
                assert_eq!(restored.as_slice(), expected);
            }
            assert_eq!(separated, split);
        }
    }

    #[test]
    fn compact_pairs_keep_cached_copy_and_dissolve_coordinates() {
        let mut src = sparse_image(37, 17);
        src.quantize(255.0);
        let mut layers = Vec::new();
        for (x, y, mode) in [(48.0, 3.0, BlendMode::Normal), (67.5, 6.25, BlendMode::Dissolve)] {
            let matrix = Mat3::translate(vec2(x, y));
            let opts = WarpOpts { mode, ..Default::default() };
            let known = Known { bytes: || Bytes::new(&src).map(Arc::new), clear: || None };
            let Planned::Later(warp) = Warp::plan((160, 32), Borrowed(&src), known, &matrix, &opts, Some(255.0)) else { panic!("expected deferred placement") };
            layers.push(*warp);
        }
        // Patch boundaries can bisect both a cached copy and a seeded
        // blend. Include untouched background on both sides of the artwork.
        let base = [37, 61, 80, 119];
        let mut over = vec![base; 160 * 32];
        draw_warps_bytes(&mut over, 160, &layers, None);
        // The raw interior alternately encloses the warps or lies inside
        // them. Reconstruct in reverse to catch stale scratch on a narrower pair.
        let mut prior = vec![base; 160 * 32];
        for (i, row) in prior.chunks_exact_mut(160).enumerate() {
            let x = [36, 116, 64, 67][i % 4];
            row[x][0] += 1;
        }
        let mut expected = prior.clone();
        draw_warps_bytes(&mut expected, 160, &layers, None);
        let mut compact = Vec::new();
        for (pair, (pixels, expected)) in prior.chunks_exact(320).zip(expected.chunks_exact(320)).enumerate().rev() {
            let cols = draw_sparse_byte_pair_over(&layers, pair * 2, pixels, base, &mut compact);
            assert_eq!(compact.len(), 2 * cols.len());
            assert!(cols.len() < 160);
            let mut restored = [base; 320];
            if !cols.is_empty() {
                for (row, src) in restored.chunks_exact_mut(160).zip(compact.chunks_exact(cols.len())) {
                    row[cols.clone()].copy_from_slice(src);
                }
            }
            assert_eq!(restored.as_slice(), expected);
        }
        for (y, row) in over.chunks_exact(160).enumerate() {
            for cols in [0..10, 53..79, 77..82, 86..131, 139..160] {
                let mut span = vec![base; cols.len()];
                draw_byte_span_over(&layers, y, cols.start, &mut span);
                assert_eq!(span, &row[cols]);
            }
        }
        let mut scratch = Vec::new();
        for (pair, rows) in over.chunks_exact(320).enumerate() {
            let cols = draw_byte_pair_on(&layers, pair * 2, base, &mut scratch);
            let mut rebuilt = [base; 320];
            for (dst, src) in rebuilt.chunks_exact_mut(160).zip(scratch.chunks_exact(cols.len().max(1))) {
                dst[cols.clone()].copy_from_slice(src);
            }
            assert_eq!(rebuilt.as_slice(), rows);
        }
        let mut reference = vec![[0; 4]; 160 * 32];
        draw_warps_bytes(&mut reference, 160, &layers, None);
        for (pair, rows) in reference.chunks_exact(320).enumerate() {
            let cols = draw_byte_pair(&layers, pair * 2, &mut scratch);
            assert_eq!(scratch.len(), 2 * cols.len());
            if cols.is_empty() {
                assert!(rows.iter().all(|px| *px == [0; 4]));
                continue;
            }
            assert!(cols.start > 0 && cols.end < 160);
            assert!(cols.start.is_multiple_of(2) && cols.end.is_multiple_of(2));
            for (row, got) in rows.chunks_exact(160).zip(scratch.chunks_exact(cols.len())) {
                assert_eq!(got, &row[cols.clone()]);
                assert!(row[..cols.start].iter().chain(&row[cols.end..]).all(|px| *px == [0; 4]));
            }
        }
    }

    struct Borrowed<'a>(&'a Image);

    impl AsRef<Image> for Borrowed<'_> {
        fn as_ref(&self) -> &Image {
            self.0
        }
    }

    /// The changed rectangle holds every pixel a warp changed, and the skipped transparent
    /// samples leave the result as the reference path draws it.
    #[test]
    fn changed_rect_covers_the_changed_pixels() {
        let src = sparse_image(90, 70);
        let mats = [
            Mat3::translate(vec2(7.0, 3.0)),
            Mat3::translate(vec2(10.25, 4.5)),
            Mat3::translate(vec2(60.0, 50.0)) * Mat3::rotate_deg(33.0) * Mat3::scale(vec2(0.9, 1.2)) * Mat3::translate(vec2(-45.0, -35.0)),
            Mat3::translate(vec2(-30.0, -20.0)),
            Mat3::scale(vec2(0.3, 0.3)),
        ];
        for (mi, m) in mats.iter().enumerate() {
            for mode in [BlendMode::Normal, BlendMode::Dissolve] {
                let opts = WarpOpts { mode, seed: 3, ..Default::default() };
                let before = test_image(120, 100, 4);
                let mut a = before.clone();
                let r = composite_warp_changed(&mut a, &src, m, &opts, None);
                let Some([x0, y0, x1, y1]) = r else { panic!("mat {mi}: the fast path tracks what it changed") };
                for (i, (p, q)) in a.data.iter().zip(&before.data).enumerate() {
                    let (x, y) = (i as u32 % a.width, i as u32 / a.width);
                    if p != q {
                        assert!(x >= x0 && x < x1 && y >= y0 && y < y1, "mat {mi} {mode:?}: ({x}, {y}) changed outside {r:?}");
                    }
                }
                let mut b = before.clone();
                composite_warp_reference(&mut b, &src, m, &opts);
                for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
                    for c in 0..4 {
                        assert!((p[c] - q[c]).abs() < 1e-4, "mat {mi} {mode:?} px {i}: {p:?} vs {q:?}");
                    }
                }
            }
        }
        let mut dst = Image::new(10, 10);
        assert_eq!(composite_warp_changed(&mut dst, &Image::new(4, 4), &Mat3::IDENTITY, &WarpOpts::default(), None), Some([u32::MAX, u32::MAX, 0, 0]));
        let stencil = WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() };
        assert_eq!(composite_warp_changed(&mut dst, &src, &Mat3::IDENTITY, &stencil, Some(255.0)), None, "stencils change the whole destination");
    }

    /// Quantising while blending equals blending, then quantising the changed rectangle of an
    /// already quantised destination (what an 8/16 bpc comp did after every layer), bit for bit.
    #[test]
    fn quantize_while_blending_matches_quantizing_after() {
        let src = sparse_image(90, 70);
        let mats = [Mat3::translate(vec2(7.0, 3.0)), Mat3::translate(vec2(60.0, 50.0)) * Mat3::rotate_deg(33.0) * Mat3::translate(vec2(-45.0, -35.0))];
        for m in &mats {
            for mode in [BlendMode::Normal, BlendMode::Dissolve] {
                for (levels, opacity) in [(255.0f32, 1.0), (32_768.0, 0.7)] {
                    let mut before = test_image(120, 100, 8);
                    for p in &mut before.data {
                        crate::quantize_px(p, levels, 1.0 / levels);
                    }
                    let opts = WarpOpts { mode, opacity, seed: 5, ..Default::default() };
                    let mut after = before.clone();
                    let Some([x0, y0, x1, y1]) = composite_warp_changed(&mut after, &src, m, &opts, None) else { panic!("fast path") };
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let i = after.idx(x, y);
                            crate::quantize_px(&mut after.data[i], levels, 1.0 / levels);
                        }
                    }
                    let mut fused = before.clone();
                    let r = composite_warp_changed(&mut fused, &src, m, &opts, Some(levels));
                    assert_eq!(r, Some([x0, y0, x1, y1]));
                    for (i, (p, q)) in fused.data.iter().zip(&after.data).enumerate() {
                        assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "{mode:?} {levels} px {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn uhd_diagonal_only_allocates_the_visible_corner_even_for_a_static_matte() {
        let src = Image::filled(401, 13, [0.25; 4]);
        let m = Mat3::translate(vec2(-2300.0, 2330.0)) * Mat3::rotate_deg(-45.0) * Mat3::scale(vec2(24.0, 1.0));
        let size = (3840, 2160);
        let opts = WarpOpts::default();
        let mut source = WarpSource::new(&src);
        let (still, x, y) = source.isolated(size, &[m], &opts).unwrap();
        assert!(still.data.iter().any(|p| p[3] > 0.0));
        assert!(still.data.len() * 10 < (size.0 * size.1) as usize);
        let tile = WarpOpts { clip: Some(Rect::new(11.0, 5.0, 3000.0, 1800.0)), ..opts };
        let (moving, left, top) = source.isolated(size, &[m, m], &tile).unwrap();
        assert!(left >= 11 && top >= 5);
        assert!(moving.data.iter().any(|p| p[3] > 0.0));
        assert_eq!(moving, still.crop(i64::from(left) - i64::from(x), i64::from(top) - i64::from(y), moving.width, moving.height));
    }

    #[test]
    fn grazing_shutter_admits_a_corner_without_losing_the_outer_halo() {
        // A bright strip with faint post-blur padding all the way to the last
        // row. The diagonal box covers the canvas but x+y stays near the origin.
        let mut src = Image::filled(401, 13, [0.00001; 4]);
        for x in 0..src.width {
            src.set(x, 6, [0.5, 0.0, 0.0, 0.5]);
        }
        let turn = Mat3::rotate_deg(-45.0);
        let miss = Mat3::translate(vec2(-177.0, 110.0)) * turn;
        let long = Mat3::translate(vec2(-136.25, 155.0)) * turn;
        let small = Mat3::translate(vec2(69.0, -42.0)) * turn * Mat3::scale(vec2(-0.24, 0.24));
        let poses = [miss, long, long, small, miss];
        let size = (129, 97);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut dense = Image::new(size.0, size.1);
            for m in &poses {
                accumulate_warp(&mut dense, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            assert!(dense.data.iter().any(|p| p[3] > 0.0 && p[3] < 0.0001));
            let opts = WarpOpts { sampling, ..Default::default() };
            let mut source = WarpSource::new(&src);
            let (crop, x, y) = source.isolated(size, &poses, &opts).unwrap();
            assert!(crop.data.len() < dense.data.len() / 4);
            let expanded = crop.crop(-i64::from(x), -i64::from(y), size.0, size.1);
            assert!(dense.data.iter().zip(&expanded.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));

            let mut expected = test_image(size.0, size.1, 9);
            let mut actual = expected.clone();
            expected.blend_from(&dense, BlendMode::Screen, 0.6, 0);
            let screen = WarpOpts { mode: BlendMode::Screen, opacity: 0.6, ..opts };
            assert!(source.blend_shutter(&mut actual, &poses, &screen));
            assert_eq!(actual, expected);
            assert!(source.isolated(size, &[miss, miss], &opts).unwrap().0.is_empty());
        }
    }

    #[test]
    fn isolated_declines_unaddressable_crop_and_inverse_but_keeps_a_small_clip() {
        let src = Image::filled(1, 1, [1.0; 4]);
        let mut source = WarpSource::new(&src);
        let size = (u32::MAX, u32::MAX);
        let huge = Mat3::scale(vec2(2147483648.0, 2147483648.0));
        assert!(source.isolated(size, &[huge], &WarpOpts::default()).is_none());
        let opts = WarpOpts { clip: Some(Rect::new(3.0, 7.0, 20.0, 16.0)), ..Default::default() };
        let (img, x, y) = source.isolated(size, &[huge], &opts).unwrap();
        assert_eq!((x, y, img.width, img.height), (3, 7, 17, 9));
        assert!(img.data.iter().all(|p| p[3] > 0.0));
        let overflow = Mat3([[1e-299, 0.0, 1e30], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert!(source.isolated((103, 55), &[overflow], &opts).is_none());
    }

    #[test]
    fn deferred_minification_keeps_the_odd_source_edge_and_original_sample_grid() {
        let mut src = test_image(513, 259, 27);
        // Repeat-edge halving must carry this one pixel through both levels.
        src.set(512, 258, [1.0, 0.0, 0.5, 1.0]);
        let size = (157, 95);
        let known = || Known { bytes: || None, clear: || None };
        for (anchor, scale, angle) in
            [(vec2(508.5, 254.5), vec2(-21.0, 23.0), 31.0), (vec2(252.0, 129.0), vec2(21.0, -23.0), 89.975), (vec2(4.5, 5.5), vec2(24.0, 24.0), -171.0)]
        {
            let m = Mat3::layer_2d(anchor, vec2(71.5, 38.5), scale, angle);
            for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
                let clip = Some(Rect::new(63.0, 30.0, 80.0, 47.0));
                let opts = WarpOpts { sampling, clip, opacity: 0.81, mode: BlendMode::Screen, ..Default::default() };
                let mut expected = test_image(size.0, size.1, 113);
                let mut actual = expected.clone();
                composite_warp(&mut expected, &src, &m, &opts);
                assert_ne!(expected.data, actual.data);
                let Planned::Later(warp) = Warp::plan(size, Borrowed(&src), known(), &m, &opts, None) else { panic!("missing warp") };
                let grid = warp.window.unwrap();
                assert!(warp.reduced.as_ref().unwrap().data.len() * 4 < grid.size.0 as usize * grid.size.1 as usize);
                draw_warps(&mut actual, &[*warp]);
                assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{angle} {sampling:?}");
            }
        }
        let dense = Mat3::scale(vec2(0.24, 0.24));
        let Planned::Later(warp) = Warp::plan(size, Borrowed(&src), known(), &dense, &WarpOpts::default(), None) else { panic!("missing dense warp") };
        assert!(warp.window.is_none());
    }

    #[test]
    fn packed_pairs_keep_global_spans_inside_a_reduced_source_window() {
        let src = test_image(769, 385, 41);
        let m = Mat3::layer_2d(vec2(662.5, 341.25), vec2(102.5, 89.25), vec2(-24.0, 24.0), 13.0);
        let clip = Some(Rect::new(65.0, 84.0, 136.0, 95.0));
        let opts = WarpOpts { clip, mode: BlendMode::Dissolve, seed: 31, ..Default::default() };
        let fill = [11, 31, 67, 177];
        let mut full = Image::filled(194, 95, crate::expand_u8(fill));
        composite_warp_changed(&mut full, &src, &m, &opts, Some(255.0));
        let known = Known { bytes: || None, clear: || None };
        let Planned::Later(warp) = Warp::plan((194, 95), Borrowed(&src), known, &m, &opts, Some(255.0)) else { panic!("missing warp") };
        assert!(warp.window.unwrap().origin.x > 0.0);
        let layers = [*warp];
        let mut bytes = vec![fill; 194 * 96];
        let mut scratch = Vec::new();
        for (i, pair) in bytes.chunks_exact_mut(388).enumerate().rev() {
            let cols = draw_byte_pair_on(&layers, i * 2, fill, &mut scratch);
            for (dst, row) in pair.chunks_exact_mut(194).zip(scratch.chunks_exact(cols.len().max(1))) {
                dst[cols.clone()].copy_from_slice(row);
            }
        }
        assert!(bytes.iter().any(|p| *p != fill));
        assert!(bytes[..full.data.len()].iter().copied().map(crate::expand_u8).eq(full.data.iter().copied()));
        assert!(bytes[full.data.len()..].iter().all(|p| *p == fill));
    }

    #[test]
    fn one_local_reduction_serves_a_clipped_shutter_without_leaking_into_the_next_draw() {
        let src = test_image(513, 259, 41);
        let pose = |x, angle, scale: f64| Mat3::layer_2d(vec2(x, 253.25), vec2(5.5, 3.75), vec2(-scale, scale), angle);
        let first = pose(495.5, 23.0, 22.0);
        let next = pose(502.75, 24.25, 21.75);
        let absent = Mat3::translate(vec2(-300.0, 20.0)) * first;
        let poses = [first, first, absent, next];
        let (w, h) = (11, 9);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut expected = Image::new(w, h);
            for m in &poses {
                accumulate_warp(&mut expected, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            assert!(expected.data.iter().any(|p| p[3] > 0.0));
            let same = |a: &Image, b: &Image| {
                assert_eq!((a.width, a.height), (b.width, b.height));
                assert!(a.data.iter().zip(&b.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{sampling:?}");
            };
            let mut source = WarpSource::new(&src);
            let clip = Some(Rect::from_size(f64::from(w), f64::from(h)));
            let opts = WarpOpts { sampling, clip, ..Default::default() };
            HALF_CALLS.set(0);
            let (crop, x, y) = source.isolated((171, 93), &poses, &opts).unwrap();
            same(&crop.crop(-i64::from(x), -i64::from(y), w, h), &expected);
            assert!(source.reduced.is_empty());
            let built = HALF_CALLS.get();
            assert!(built > 0 && built < poses.len());

            let (matte, mx, my) = source.isolated_shutter_window((171, 93), &poses, sampling, 0.67, clip).unwrap();
            let mut placed = Image::new(w, h);
            placed.blend_from(&expected, BlendMode::Normal, 0.67, 0);
            same(&matte.crop(-i64::from(mx), -i64::from(my), w, h), &placed);
            assert!(source.reduced.is_empty());

            let mut actual = test_image(w, h, 113);
            let mut full = actual.clone();
            let blend = WarpOpts { sampling, opacity: 0.73, mode: BlendMode::Screen, ..Default::default() };
            full.blend_from(&expected, blend.mode, blend.opacity, 0);
            assert!(source.blend_shutter(&mut actual, &poses, &blend));
            same(&actual, &full);
            assert!(source.reduced.is_empty());

            // Another draw visits a different region and mixes two depths.
            let mixed = [pose(19.5, 13.0, 22.0), pose(15.0, 14.5, 41.0)];
            let mut sum = Image::new(w, h);
            for m in &mixed {
                accumulate_warp(&mut sum, &src, m, sampling, 0.5);
            }
            full.blend_from(&sum, blend.mode, blend.opacity, 0);
            assert!(source.blend_shutter(&mut actual, &mixed, &blend));
            assert!(!source.reduced.is_empty());
            same(&actual, &full);
        }
    }

    #[test]
    fn reflected_corner_preserves_the_mip_and_weight_without_a_canvas_sized_crop() {
        let src = test_image(2049, 17, 47);
        let size = (257, 193);
        let pose = |y: f64, scale: f64| Mat3::layer_2d(vec2(1024.5, 8.5), vec2(16.25, y), vec2(-scale, scale), 45.0);
        // All three enclosing boxes cover the canvas. Only a few pixels
        // near the lower left lie on the strip, and none for the last pose.
        let small = pose(174.5, 37.5);
        let large = pose(181.25, 100.0);
        let miss = pose(240.5, 37.5);
        let mut source = WarpSource::new(&src);
        let (empty, _, _) = source.isolated(size, &[miss], &WarpOpts::default()).unwrap();
        assert!(empty.is_empty() && source.reduced.is_empty());
        let plan = |m: &Mat3, opts: &WarpOpts| Warp::plan(size, Borrowed(&src), Known { bytes: || None, clear: || None }, m, opts, None);
        HALF_CALLS.set(0);
        assert!(matches!(plan(&miss, &WarpOpts::default()), Planned::Nothing));
        let mut untouched = Image::new(size.0, size.1);
        assert_eq!(source.blend_shutter_changed(&mut untouched, &[miss, miss], &WarpOpts::default(), None), Some([0; 4]));
        assert_eq!(HALF_CALLS.get(), 0);
        let poses = [small, miss, large, large, small];
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let opts = WarpOpts { sampling, opacity: 0.73, ..Default::default() };
            let mut full = Image::new(size.0, size.1);
            composite_warp(&mut full, &src, &small, &opts);
            let compare = |(crop, x, y): (Image, u32, u32), expected: &Image| {
                assert!(crop.data.len() * 10 < expected.data.len());
                assert!(expected.data.iter().any(|p| p[3] > 0.0));
                let expanded = crop.crop(-i64::from(x), -i64::from(y), size.0, size.1);
                assert!(expanded.data.iter().zip(&expected.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)), "{sampling:?}");
            };
            compare(source.isolated(size, &[small], &opts).unwrap(), &full);
            let Planned::Later(hit) = plan(&small, &opts) else { panic!("visible corner lost") };
            let mut deferred = Image::new(size.0, size.1);
            draw_warps(&mut deferred, &[*hit]);
            assert_eq!(deferred, full);

            let mut sum = Image::new(size.0, size.1);
            for m in &poses {
                accumulate_warp(&mut sum, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            let clip = Some(Rect::new(7.0, 9.0, 251.0, 189.0));
            let mut expected = Image::new(size.0, size.1);
            expected.blend_from_at(&sum.crop(7, 9, 244, 180), 7, 9, BlendMode::Normal, opts.opacity, opts.seed);
            compare(source.isolated_shutter_window(size, &poses, sampling, opts.opacity, clip).unwrap(), &expected);
        }
    }

    #[test]
    fn odd_matte_window_keeps_off_crop_weight_and_global_mip_sampling() {
        let src = test_image(27, 17, 53);
        let large = Mat3::layer_2d(vec2(13.5, 8.5), vec2(157.5, 90.5), vec2(-570.0, 840.0), -33.0);
        let small = Mat3::layer_2d(vec2(13.5, 8.5), vec2(163.25, 90.5), vec2(29.0, 37.0), 47.0);
        let poses = [Mat3::IDENTITY, large, large, small, Mat3::translate(vec2(-60.0, 0.0))];
        let size = (171, 99);
        let clip = Some(Rect::new(150.0, 78.0, 171.0, 99.0));
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut full = Image::new(size.0, size.1);
            for m in &poses {
                accumulate_warp(&mut full, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            let opts = WarpOpts { sampling, clip, ..Default::default() };
            let (crop, x, y) = WarpSource::new(&src).isolated(size, &poses, &opts).unwrap();
            assert_eq!((x, y, crop.width, crop.height), (150, 78, 21, 21));
            let expected = full.crop(150, 78, 21, 21);
            let (row_crop, rx, ry) = WarpSource::new(&src).isolated_shutter_window(size, &poses, sampling, 0.75, clip).unwrap();
            let mut blended = Image::new(expected.width, expected.height);
            blended.blend_from(&expected, BlendMode::Normal, 0.75, 0);
            assert_eq!((rx, ry, row_crop.width, row_crop.height), (x, y, crop.width, crop.height));
            assert_eq!(row_crop.data, blended.data, "{sampling:?}");
            assert!(expected.data.iter().any(|p| p[3] > 0.0));
            assert!(crop.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{sampling:?}");
        }
    }

    #[test]
    fn whole_shift_can_end_at_the_last_addressable_canvas_edge() {
        let src = Image::filled(13, 7, [1.0; 4]);
        let edge = u32::MAX;
        let (left, top) = (edge - 9, edge - 5);
        let m = Mat3::translate(vec2(f64::from(left), f64::from(top)));
        let clip = Some(Rect::new(f64::from(left), f64::from(top), f64::from(edge), f64::from(edge)));
        let opts = WarpOpts { clip, ..Default::default() };
        let (crop, x, y) = WarpSource::new(&src).isolated((edge, edge), &[m], &opts).unwrap();
        assert_eq!((x, y), (left, top));
        assert_eq!(crop, src.crop(0, 0, 9, 5));
    }

    #[test]
    fn nearly_perpendicular_rows_can_cross_the_edge_at_the_far_end() {
        let n = 8191;
        for (p, step) in [(-1.0 - 2e-9, 5e-13), (18.0 + 2e-9, -5e-13)] {
            let (lo, hi) = span(p, step, -1.0, 18.0, n);
            let hit = |i: usize| (-1.0..=18.0).contains(&(p + step * i as f64));
            assert!(!hit(0) && hit(n - 1));
            assert!((0..n).filter(|&i| hit(i)).all(|i| (lo..hi).contains(&i)));
        }
    }

    #[test]
    fn isolated_shutter_declines_an_overflowing_inverse() {
        let src = test_image(17, 9, 3);
        let huge = Mat3([[1e-200, 0.0, 1e150], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let poses = [Mat3::IDENTITY, huge];
        assert!(WarpSource::new(&src).isolated((93, 57), &poses, &WarpOpts::default()).is_none());
    }

    #[test]
    fn cropped_warps_keep_canvas_sampling_and_dissolve_coordinates() {
        let src = test_image(39, 27, 13);
        let mats = [
            Mat3::translate(vec2(70.5, 40.5)) * Mat3::scale(vec2(1.5, 1.5)),
            Mat3::translate(vec2(60.0, 55.0)),
            Mat3::translate(vec2(40.75, 50.5)) * Mat3::rotate_deg(13.0) * Mat3::scale(vec2(0.25, 0.25)),
            Mat3::translate(vec2(-100.0, 0.0)),
        ];
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            for matrices in [&mats[..1], &mats[..]] {
                let clip = (matrices.len() == 1).then(|| Rect::new(81.0, 44.0, 120.0, 98.0));
                let opts = WarpOpts { sampling, clip, ..Default::default() };
                let mut full = Image::new(200, 120);
                if let [m] = matrices {
                    composite_warp(&mut full, &src, m, &opts);
                } else {
                    for m in matrices {
                        accumulate_warp(&mut full, &src, m, sampling, 1.0 / matrices.len() as f32);
                    }
                }
                let (crop, x, y) = WarpSource::new(&src).isolated((full.width, full.height), matrices, &opts).unwrap();
                assert!(x > 0 && y > 0 && crop.data.len() < full.data.len());
                let expanded = crop.crop(-i64::from(x), -i64::from(y), full.width, full.height);
                assert!(full.data.iter().zip(&expanded.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
                let mut a = test_image(full.width, full.height, 7);
                let mut b = a.clone();
                a.blend_from(&full, BlendMode::Dissolve, 0.73, 19);
                b.blend_from_at(&crop, x, y, BlendMode::Dissolve, 0.73, 19);
                assert_eq!(a, b);
            }
        }
    }

    /// Accumulating sub-samples equals warping each into its own image and summing.
    #[test]
    fn accumulate_matches_per_sample_images() {
        let src = test_image(30, 20, 11);
        let persp = Mat3::square_to_quad([vec2(5.0, 4.0), vec2(40.0, 2.0), vec2(44.0, 30.0), vec2(2.0, 35.0)]) * Mat3::scale(vec2(1.0 / 30.0, 1.0 / 20.0));
        let mats = [Mat3::translate(vec2(3.0, 4.0)), Mat3::translate(vec2(5.5, 4.25)) * Mat3::rotate_deg(12.0), persp];
        let k = 1.0 / mats.len() as f32;
        let mut fast = Image::new(48, 40);
        let mut slow = Image::new(48, 40);
        for m in &mats {
            accumulate_warp(&mut fast, &src, m, Sampling::Bilinear, k);
            let mut img = Image::new(48, 40);
            composite_warp_reference(&mut img, &src, m, &WarpOpts::default());
            for (a, b) in slow.data.iter_mut().zip(&img.data) {
                for c in 0..4 {
                    a[c] += b[c] * k;
                }
            }
        }
        for (p, q) in fast.data.iter().zip(&slow.data) {
            for c in 0..4 {
                assert!((p[c] - q[c]).abs() < 1e-4, "{p:?} vs {q:?}");
            }
        }
    }

    #[test]
    fn shutter_rows_preserve_full_image_accumulation_and_dissolve_phase() {
        let src = test_image(103, 61, 13);
        let mats = [
            Mat3::translate(vec2(7.0, 9.0)),
            Mat3::translate(vec2(12.25, 5.5)) * Mat3::rotate_deg(7.0),
            Mat3::translate(vec2(-200.0, -100.0)),
            Mat3::translate(vec2(29.5, 23.0)) * Mat3::scale(vec2(0.24, 0.24)),
            Mat3::translate(vec2(13.0, 35.0)) * Mat3::scale(vec2(0.4, 0.4)),
        ];
        let mut source = WarpSource::new(&src);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            for (w, h) in [(97, 55), (177, 111)] {
                let mut sum = Image::new(w, h);
                for m in &mats {
                    accumulate_warp(&mut sum, &src, m, sampling, 1.0 / mats.len() as f32);
                }
                for mode in [BlendMode::Normal, BlendMode::Multiply, BlendMode::Dissolve] {
                    let opts = WarpOpts { sampling, mode, opacity: 0.63, seed: 79, clip: None };
                    let mut expected = test_image(w, h, 19);
                    let mut actual = expected.clone();
                    expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                    assert!(source.blend_shutter(&mut actual, &mats, &opts));
                    assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{mode:?} {sampling:?} {w}x{h}");
                }
            }
        }
    }

    #[test]
    fn returning_shutter_spans_visit_each_touched_column_once_and_leave_gaps() {
        let mut spans = Vec::new();
        let mut current = RowSpan::NONE;
        let mut expected = [false; 257];
        for (a, b) in [(209, 230), (17, 21), (46, 52), (19, 50), (0, 0), (200, 211), (256, 257)] {
            current.record(RowSpan { a, b }, &mut spans);
            expected[a..b].fill(true);
        }
        let mut seen = [false; 257];
        current.visit_union(&mut spans, |a, b| {
            assert!(!seen[a..b].contains(&true));
            seen[a..b].fill(true);
        });
        assert_eq!(seen, expected);
        RowSpan::NONE.visit_union(&mut spans, |_, _| panic!("stale shutter row"));
    }

    #[test]
    fn sparse_rotating_shutter_keeps_intermediate_blur_tails_and_canvas_noise() {
        let mut src = Image::new(33, 25);
        src.set(8, 8, [0.75, 0.25, 0.5, 1.0]);
        src.set(24, 16, [0.5, 0.25, 0.125, 0.75]);
        let pose = |x, y, angle, sx, sy| Mat3::translate(vec2(x, y)) * Mat3::rotate_deg(angle) * Mat3::scale(vec2(sx, sy));
        let first = pose(1.0, 6.0, 0.0, 1.0, 1.0);
        let poses = [
            first,
            pose(311.75, 28.5, 37.0, -1.5, 1.25),
            pose(130.5, 101.25, -23.0, 0.24, 0.31),
            pose(336.0, -3.25, 70.0, 1.3, 1.0),
            pose(-89.0, 200.0, 11.0, 0.8, 1.1),
            first,
        ];
        for sigma in [1.4, 3.5] {
            let blurred = if crate::gaussian_is_exact(sigma, sigma) {
                crate::gaussian_blur_exact(&src, sigma, sigma, false)
            } else {
                crate::gaussian_blur(&src, sigma, sigma, false)
            };
            let mut sum = Image::new(337, 111);
            for m in &poses {
                accumulate_warp(&mut sum, &blurred, m, Sampling::Bicubic, 1.0 / poses.len() as f32);
            }
            assert!(sum.data[90 * 337..].iter().any(|p| p[3] > 0.0));
            for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
                let opts = WarpOpts { sampling: Sampling::Bicubic, opacity: 0.81, mode, seed: 53, clip: None };
                let mut expected = test_image(337, 111, 41);
                let mut actual = expected.clone();
                expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                assert!(WarpSource::new(&blurred).blend_shutter(&mut actual, &poses, &opts));
                assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
            }
        }
    }

    #[test]
    fn rotating_shutter_keeps_faint_blur_tails_and_clears_scratch_between_rows() {
        let mut stripe = Image::new(139, 27);
        for x in 10..129 {
            let a = if x < 41 { 1e-8 } else { 0.75 };
            stripe.data[13 * 139 + x] = [a, a * 0.5, 0.0, a];
        }
        let src = crate::gaussian_blur(&stripe, 2.25, 2.25, false);
        let pose = Mat3::translate(vec2(43.25, 11.5)) * Mat3::rotate_deg(43.0) * Mat3::scale(vec2(1.45, 0.9));
        let matrices = [
            pose,
            pose,
            Mat3::translate(vec2(201.5, 44.25)) * Mat3::rotate_deg(-24.0) * Mat3::scale(vec2(-0.35, 0.35)),
            Mat3::translate(vec2(100.0, 44.0)),
            Mat3::translate(vec2(-500.0, 0.0)),
        ];
        let mut source = WarpSource::new(&src);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut sum = Image::new(305, 221);
            for m in &matrices {
                accumulate_warp(&mut sum, &src, m, sampling, 1.0 / matrices.len() as f32);
            }
            assert!(sum.data.iter().any(|p| p[3] > 0.0 && p[3] < 1e-6));
            for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
                let opts = WarpOpts { sampling, mode, opacity: 0.73, seed: 83, clip: None };
                let mut expected = if mode == BlendMode::Normal { Image::new(305, 221) } else { test_image(305, 221, 41) };
                let mut actual = expected.clone();
                expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                if mode == BlendMode::Normal {
                    let (crop, x, y) = source.isolated_shutter((305, 221), &matrices, sampling, opts.opacity).unwrap();
                    assert!(x > 0 && y > 0 && crop.width < expected.width && crop.height < expected.height);
                    let expanded = crop.crop(-i64::from(x), -i64::from(y), expected.width, expected.height);
                    assert!(expanded.data.iter().zip(&expected.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)), "{sampling:?}");
                }
                assert!(source.blend_shutter(&mut actual, &matrices, &opts));
                assert!(actual.data.iter().zip(&expected.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)), "{sampling:?} {mode:?}");
            }
        }
    }

    #[test]
    fn shutter_rounds_only_after_blending_and_reports_all_changed_pixels() {
        let src = test_image(13, 9, 17).crop(-37, -23, 97, 67);
        let poses = [Mat3::translate(vec2(7.75, 3.25)), Mat3::translate(vec2(69.25, 9.0)) * Mat3::rotate_deg(58.0), Mat3::translate(vec2(-250.0, 3.25))];
        let mut source = WarpSource::new(&src);
        let mut sum = Image::new(119, 93);
        for m in &poses {
            accumulate_warp(&mut sum, &src, m, Sampling::Bilinear, 1.0 / poses.len() as f32);
        }
        for levels in [255.0, 32768.0] {
            let mut base = test_image(sum.width, sum.height, 5);
            let width = sum.width as usize;
            for row in base.data.chunks_mut(width) {
                crate::quantize_row(row, levels);
            }
            for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::DancingDissolve] {
                let opts = WarpOpts { mode, opacity: 0.71, seed: 117, ..Default::default() };
                let mut expected = base.clone();
                expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                for row in expected.data.chunks_mut(width) {
                    crate::quantize_row(row, levels);
                }
                let mut actual = base.clone();
                let [l, t, r, b] = source.blend_shutter_changed(&mut actual, &poses, &opts, Some(levels)).unwrap();
                assert!(l > 0 && t > 0 && r < sum.width && b < sum.height);
                for (i, (p, q)) in actual.data.iter().zip(&expected.data).enumerate() {
                    assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "{levels} {mode:?} at {i}");
                    if p != &base.data[i] {
                        let (x, y) = ((i % width) as u32, (i / width) as u32);
                        assert!((l..r).contains(&x) && (t..b).contains(&y));
                    }
                }
            }
        }
    }

    #[test]
    fn stepped_shutter_gap_can_close_without_applying_the_blend_twice() {
        let src = test_image(29, 15, 73);
        let mut source = WarpSource::new(&src);
        let a = Mat3::translate(vec2(5.0, 9.0));
        let b = Mat3::translate(vec2(460.5, 9.25));
        let crossing = Mat3::translate(vec2(28.0, 4.5)) * Mat3::scale(vec2(16.0, 1.0));
        for poses in [[a, b, b, a], [a, b, crossing, a]] {
            let mut sum = Image::new(503, 35);
            for m in &poses {
                accumulate_warp(&mut sum, &src, m, Sampling::Bilinear, 1.0 / poses.len() as f32);
            }
            for mode in [BlendMode::Screen, BlendMode::Dissolve] {
                let opts = WarpOpts { mode, opacity: 0.65, seed: 197, ..Default::default() };
                let mut expected = test_image(503, 35, 31);
                let mut actual = expected.clone();
                expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                assert!(source.blend_shutter(&mut actual, &poses, &opts));
                assert!(actual.data.iter().zip(&expected.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)), "{mode:?}");
            }
        }
    }

    #[test]
    fn clipped_shutter_keeps_intermediate_rotations_mip_levels_and_global_noise() {
        let src = test_image(97, 45, 21);
        let miss = Mat3::translate(vec2(-120.0, 50.0));
        let middle = Mat3::translate(vec2(65.75, 12.25)) * Mat3::rotate_deg(68.0);
        let small = Mat3::translate(vec2(56.0, 35.0)) * Mat3::scale(vec2(-0.24, 0.24));
        let poses = [miss, middle, middle, small, Mat3::translate(vec2(112.0, 50.0))];
        let original = test_image(109, 81, 13);
        let mut source = WarpSource::new(&src);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut sum = Image::new(109, 81);
            for m in &poses {
                accumulate_warp(&mut sum, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            for mode in [BlendMode::Screen, BlendMode::Dissolve] {
                let opts = WarpOpts { sampling, mode, opacity: 0.73, seed: 43, clip: Some(Rect::new(41.0, 24.0, 68.0, 61.0)) };
                let mut expected = original.clone();
                let patch = sum.crop(41, 24, 27, 37);
                expected.blend_from_at(&patch, 41, 24, mode, opts.opacity, opts.seed);
                assert_ne!(expected, original);
                let mut actual = original.clone();
                assert!(source.blend_shutter_changed(&mut actual, &poses, &opts, None).is_some());
                assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)));
                assert!(source.blend_shutter_changed(&mut actual, &[middle, Mat3::scale(vec2(0.0, 1.0))], &opts, None).is_none());
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn disjoint_and_bridged_shutter_spans_match_a_full_odd_canvas() {
        let src = test_image(27, 9, 51);
        let pose = |x, y, angle, sx| Mat3::translate(vec2(x, y)) * Mat3::rotate_deg(angle) * Mat3::scale(vec2(sx, 1.0));
        let poses = [
            pose(60.0, 5.0, 0.0, 1.0),
            pose(16.0, 5.0, 0.0, 1.0),
            pose(38.0, 5.0, 0.0, 1.0), // joins the two earlier runs
            pose(183.5, 9.75, 89.999999, 1.0),
            pose(145.5, 45.25, 37.0, -1.5),
            pose(199.0, 82.5, -17.0, 0.2),
            pose(-50.0, -30.0, 0.0, 1.0),
        ];
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut sum = Image::new(201, 87);
            for m in &poses {
                accumulate_warp(&mut sum, &src, m, sampling, 1.0 / poses.len() as f32);
            }
            for mode in [BlendMode::Screen, BlendMode::Dissolve] {
                let opts = WarpOpts { sampling, mode, opacity: 0.78, seed: 29, clip: None };
                let mut expected = test_image(201, 87, 71);
                let mut actual = expected.clone();
                expected.blend_from(&sum, mode, opts.opacity, opts.seed);
                assert!(WarpSource::new(&src).blend_shutter(&mut actual, &poses, &opts));
                assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{mode:?} {sampling:?}");
            }
        }
    }

    #[test]
    fn stepped_shutters_preserve_weight_rounding_misses_and_revisited_poses() {
        let src = test_image(19, 17, 47);
        let a = Mat3::translate(vec2(21.5, 5.5));
        let b = Mat3::translate(vec2(53.75, 12.25)) * Mat3::scale(vec2(0.3, 0.3));
        let miss = Mat3::translate(vec2(-100.0, -100.0));
        let near = Mat3::translate(vec2(21.5 + 1e-10, 5.5));
        let mut poses = vec![a; 10];
        poses.extend([b; 10]);
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let mut extended = poses.clone();
            extended.extend([miss, miss, a, near, a, a]);
            for matrices in [&poses, &extended] {
                let mut reference = Image::new(121, 65);
                for m in matrices {
                    accumulate_warp(&mut reference, &src, m, sampling, 1.0 / matrices.len() as f32);
                }
                let opts = WarpOpts { sampling, ..Default::default() };
                let mut source = WarpSource::new(&src);
                let (crop, x, y) = source.isolated((121, 65), matrices, &opts).unwrap();
                let expanded = crop.crop(-i64::from(x), -i64::from(y), 121, 65);
                assert!(reference.data.iter().zip(&expanded.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
                let mut expected = test_image(121, 65, 9);
                let mut actual = expected.clone();
                expected.blend_from(&reference, opts.mode, opts.opacity, opts.seed);
                assert!(source.blend_shutter(&mut actual, matrices, &opts));
                assert!(actual.data.iter().zip(&expected.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
            }
        }
    }

    #[test]
    fn declined_shutters_never_write_a_partial_sample() {
        let src = test_image(33, 17, 12);
        let mut source = WarpSource::new(&src);
        let original = test_image(47, 27, 9);
        let mut dst = original.clone();
        let first = Mat3::translate(vec2(2.25, 1.0));
        for (last, opts) in [
            (Mat3::scale(vec2(0.0, 0.0)), WarpOpts::default()),
            (first, WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() }),
            (first, WarpOpts { clip: Some(Rect::new(3.0, 3.0, 21.0, 15.0)), ..Default::default() }),
        ] {
            assert!(!source.blend_shutter(&mut dst, &[first, last], &opts));
            assert_eq!(original, dst);
        }
        let singular = Mat3::scale(vec2(0.0, 1.0));
        assert!(source.isolated_shutter((47, 27), &[first, singular], Sampling::Bilinear, 0.5).is_none());
        assert!(source.isolated_shutter((17, 11), &[first, first], Sampling::Bilinear, 0.5).is_none());
        let miss = Mat3::translate(vec2(-100.0, 0.0));
        let (empty, _, _) = source.isolated_shutter((47, 27), &[miss, miss], Sampling::Bilinear, 0.5).unwrap();
        assert!(empty.is_empty());
        assert!(source.blend_shutter(&mut dst, &[miss, miss], &WarpOpts::default()));
        assert_eq!(original, dst);
    }

    #[test]
    fn single_stencil_tiles_match_full_rows_including_misses_and_reduced_sources() {
        let src = test_image(89, 45, 8);
        let mut source = WarpSource::new(&src);
        let base = test_image(113, 61, 17);
        let tile = base.crop(43, 13, 29, 21);
        let clip = Some(Rect::new(43.0, 13.0, 72.0, 34.0));
        let across = Mat3::translate(vec2(0.25, 5.5)) * Mat3::rotate_deg(11.0);
        let reduced = Mat3::translate(vec2(61.5, 15.75)) * Mat3::scale(vec2(-0.19, 0.19));
        let outside = Mat3::translate(vec2(81.0, 4.0));
        for mode in [BlendMode::StencilAlpha, BlendMode::StencilLuma, BlendMode::SilhouetteAlpha, BlendMode::SilhouetteLuma] {
            for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
                let opts = WarpOpts { mode, sampling, opacity: 0.71, ..Default::default() };
                for pose in [across, reduced, outside] {
                    let mut dense = base.clone();
                    composite_warp(&mut dense, &src, &pose, &opts);
                    let mut actual = tile.clone();
                    assert!(source.stencil_at(&mut actual, (113, 61), (43, 13), &pose, &WarpOpts { clip, ..opts }));
                    assert_eq!(actual, dense.crop(43, 13, 29, 21), "{mode:?} {sampling:?}");
                }
            }
        }
        let opts = WarpOpts { clip, mode: BlendMode::StencilAlpha, ..Default::default() };
        let mut unchanged = tile.clone();
        assert!(!source.stencil_at(&mut unchanged, (113, 61), (44, 13), &across, &opts));
        assert!(!source.stencil_at(&mut unchanged, (113, 61), (43, 13), &Mat3::scale(vec2(0.0, 1.0)), &opts));
        assert_eq!(unchanged, tile);
    }

    #[test]
    fn stencil_writes_stop_at_the_consumer_even_when_a_shutter_settles() {
        let src = test_image(19, 15, 4);
        let base = test_image(77, 53, 63);
        let pose = Mat3::translate(vec2(28.75, 14.5)) * Mat3::rotate_deg(19.0);
        let missed = Mat3::translate(vec2(-150.0, 3.0));
        let opts = WarpOpts { mode: BlendMode::StencilLuma, opacity: 0.7, ..Default::default() };
        let limited = WarpOpts { clip: Some(Rect::new(17.0, 11.0, 58.0, 32.0)), ..opts };
        for poses in [&[pose][..], &[pose, missed][..], &[missed, missed][..]] {
            let mut full = base.clone();
            let mut actual = base.crop(9, 7, 57, 35);
            if let [matrix] = poses {
                composite_warp(&mut full, &src, matrix, &opts);
                let mut clipped = base.clone();
                composite_warp(&mut clipped, &src, matrix, &limited);
                actual = clipped.crop(9, 7, 57, 35);
            } else {
                let mut source = WarpSource::new(&src);
                source.blend_shutter_changed(&mut full, poses, &opts, None).unwrap();
                source.blend_shutter_at(&mut actual, (77, 53), (9, 7), poses, &limited, None).unwrap();
            }
            for y in 7..42 {
                for x in 9..66 {
                    let expected = if (17..58).contains(&x) && (11..32).contains(&y) { &full } else { &base };
                    assert_eq!(actual.get(x - 9, y - 7), expected.get(x, y));
                }
            }
        }
    }

    #[test]
    fn clipped_shutters_apply_stencil_exteriors_but_keep_silhouette_gaps() {
        let src = test_image(43, 23, 9);
        let miss = Mat3::translate(vec2(-100.0, -50.0));
        let a = Mat3::translate(vec2(8.25, 7.75)) * Mat3::rotate_deg(31.0);
        let b = Mat3::translate(vec2(101.5, 19.25)) * Mat3::scale(vec2(-0.23, 0.23));
        let mut source = WarpSource::new(&src);
        let mut base = test_image(123, 55, 23);
        let clip = Rect::new(5.0, 4.0, 111.0, 49.0);
        let (w, h) = (base.width, base.height);
        // Exercise the actual multiply-by-zero semantics on untouched pixels.
        base.set(57, 10, [-2.0, 1.5, 0.1, 0.75]);
        for poses in [[miss, a, a, b], [miss; 4]] {
            let mut sum = Image::new(w, h);
            for m in &poses {
                accumulate_warp(&mut sum, &src, m, Sampling::Bicubic, 1.0 / poses.len() as f32);
            }
            for levels in [None, Some(255.0), Some(32768.0)] {
                let mut initial = base.clone();
                if let Some(l) = levels {
                    crate::quantize_row(&mut initial.data, l);
                }
                for mode in [BlendMode::StencilAlpha, BlendMode::StencilLuma, BlendMode::SilhouetteAlpha, BlendMode::SilhouetteLuma, BlendMode::Dissolve] {
                    let opts = WarpOpts { sampling: Sampling::Bicubic, opacity: 0.69, mode, seed: 47, clip: Some(clip) };
                    let mut full = initial.clone();
                    full.blend_from(&sum, mode, opts.opacity, opts.seed);
                    if let Some(l) = levels {
                        crate::quantize_row(&mut full.data, l);
                    }
                    let mut actual = initial.clone();
                    let [x0, y0, x1, y1] = source.blend_shutter_changed(&mut actual, &poses, &opts, levels).unwrap();
                    for (i, p) in actual.data.iter().enumerate() {
                        let (x, y) = (i as u32 % w, i as u32 / w);
                        let inside = (5..111).contains(&x) && (4..49).contains(&y);
                        let expected = if inside { full.data[i] } else { initial.data[i] };
                        assert_eq!(p.map(f32::to_bits), expected.map(f32::to_bits), "{mode:?} {levels:?} at {x},{y}");
                        if expected != initial.data[i] {
                            assert!((x0..x1).contains(&x) && (y0..y1).contains(&y));
                        }
                    }
                }
            }
        }
        let opts = WarpOpts { mode: BlendMode::StencilLuma, clip: Some(clip), ..Default::default() };
        let mut actual = base.clone();
        assert!(source.blend_shutter_changed(&mut actual, &[a, Mat3::scale(vec2(0.0, 1.0))], &opts, None).is_none());
        assert_eq!(actual, base);
    }

    #[test]
    fn zooming_corner_filters_only_reached_texels_and_never_caches_partial_levels() {
        let mut src = test_image(513, 385, 27);
        src.set(512, 384, [1.0, 0.125, 0.5, 1.0]);
        let a = Mat3::translate(vec2(-94.25, -70.25)) * Mat3::scale(vec2(0.2, 0.2));
        let b = Mat3::translate(vec2(-70.25, -94.25)) * Mat3::rotate_deg(90.0) * Mat3::scale(vec2(0.2, -0.2));
        let c = Mat3::translate(vec2(-56.0, -41.0)) * Mat3::scale(vec2(0.12, 0.12));
        let poses = [a, a, b, c, Mat3::translate(vec2(-509.0, -380.0))];
        let size = (47, 37);
        let same = |a: &Image, b: &Image| {
            assert_eq!((a.width, a.height), (b.width, b.height));
            assert!(a.data.iter().zip(&b.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
        };
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            let opts = WarpOpts { sampling, ..Default::default() };
            let mut reference = Image::new(size.0, size.1);
            let mut full = WarpSource::new(&src);
            HALF_PIXELS.set(0);
            for m in &poses {
                full.accumulate(&mut reference, m, sampling, 1.0 / poses.len() as f32);
            }
            let filtered = HALF_PIXELS.get();
            assert!(reference.data.iter().any(|p| p[3] > 0.0));

            let mut source = WarpSource::new(&src);
            HALF_PIXELS.set(0);
            let (patch, x, y) = source.isolated(size, &poses, &opts).unwrap();
            assert!(HALF_PIXELS.get() * 10 < filtered);
            same(&patch.crop(-i64::from(x), -i64::from(y), size.0, size.1), &reference);

            let clip = Some(Rect::new(2.0, 1.0, 7.0, 6.0));
            let mut tile = Image::new(5, 5);
            tile.blend_from(&reference.crop(2, 1, 5, 5), BlendMode::Normal, 0.75, 0);
            HALF_PIXELS.set(0);
            let (patch, x, y) = source.isolated_shutter_window(size, &poses, sampling, 0.75, clip).unwrap();
            assert!(HALF_PIXELS.get() * 10 < filtered);
            assert!(x >= 2 && y >= 1 && x + patch.width <= 7 && y + patch.height <= 6);
            same(&patch.crop(2 - i64::from(x), 1 - i64::from(y), 5, 5), &tile);

            let mut actual = test_image(size.0, size.1, 14);
            let mut expected = actual.clone();
            expected.blend_from(&reference, BlendMode::Normal, 1.0, 0);
            HALF_PIXELS.set(0);
            assert!(source.blend_shutter(&mut actual, &poses, &opts));
            assert!(HALF_PIXELS.get() * 10 < filtered);
            same(&actual, &expected);

            // This time the opposite corner is visible. A partially populated
            // level accidentally retained by either draw would read back zero.
            let other = Mat3::scale(vec2(0.2, 0.2));
            let mut fresh = Image::new(size.0, size.1);
            let mut reused = fresh.clone();
            full.accumulate(&mut fresh, &other, sampling, 1.0);
            source.accumulate(&mut reused, &other, sampling, 1.0);
            same(&reused, &fresh);
        }
    }

    #[test]
    fn distant_minified_poses_share_the_full_reduction_when_their_union_is_dense() {
        let src = test_image(513, 385, 29);
        let first = Mat3::scale(vec2(0.2, 0.2));
        let last = Mat3::translate(vec2(-94.25, -70.25)) * first;
        let mut source = WarpSource::new(&src);
        let mut actual = Image::new(47, 37);
        let opts = WarpOpts::default();
        HALF_PIXELS.set(0);
        assert!(source.blend_shutter(&mut actual, &[first, last], &opts));
        let filtered = HALF_PIXELS.get();
        let mut next = Image::new(47, 37);
        source.accumulate(&mut next, &first, opts.sampling, 1.0);
        assert!(filtered > 0 && HALF_PIXELS.get() == filtered);
        let mut sum = Image::new(47, 37);
        for pose in [first, last] {
            accumulate_warp(&mut sum, &src, &pose, opts.sampling, 0.5);
        }
        let mut expected = Image::new(47, 37);
        expected.blend_from(&sum, BlendMode::Normal, 1.0, 0);
        assert_eq!(actual, expected);
    }

    #[test]
    fn shutter_reuses_visible_levels_across_scale_changes() {
        let src = test_image(129, 73, 11);
        let mut source = WarpSource::new(&src);
        let mut acc = Image::new(41, 31);
        let scale = |s| Mat3::scale(vec2(s, s));
        HALF_CALLS.set(0);
        for m in [Mat3::translate(vec2(1e20, 0.0)) * scale(0.01), scale(0.0)] {
            source.accumulate(&mut acc, &m, Sampling::Bilinear, 0.1);
        }
        assert_eq!(HALF_CALLS.get(), 0);
        let mats = [0.1, 0.25, 0.5, 0.249, 0.499, 0.1].map(|s| Mat3::translate(vec2(-2.3, 1.2)) * scale(s));
        source.accumulate(&mut acc, &mats[0], Sampling::Bilinear, 0.1);
        let built = HALF_CALLS.get();
        assert!(built > 0);
        for m in &mats[1..] {
            source.accumulate(&mut acc, m, Sampling::Bilinear, 0.1);
        }
        assert_eq!(HALF_CALLS.get(), built);

        let mut fresh = Image::new(acc.width, acc.height);
        for m in &mats {
            accumulate_warp(&mut fresh, &src, m, Sampling::Bilinear, 0.1);
        }
        for (p, q) in acc.data.iter().zip(&fresh.data) {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits));
        }
    }

    #[test]
    fn downscale_preserves_average() {
        let src = Image::filled(64, 64, [0.25, 0.5, 0.75, 1.0]);
        let out = resample(&src, 8, 8);
        let p = out.get(4, 4);
        assert!((p[1] - 0.5).abs() < 1e-4 && (p[3] - 1.0).abs() < 1e-4, "{p:?}");
    }
}
