//! What a comp's layers are drawn on.

use std::sync::Arc;

use effectcraft_effects::Buf;
use effectcraft_raster::warp::{Warp, draw_warps_at, draw_warps_bytes_at};
use effectcraft_raster::{Image, Pack, expand_u8, quantize_px_u8};
use rayon::prelude::*;

use crate::color::PxRect;

/// A layer's pixels, kept until they are drawn.
pub(crate) struct Source(pub Arc<Buf>);

impl AsRef<Image> for Source {
    fn as_ref(&self) -> &Image {
        &self.0.img
    }
}

/// An image that layers are drawn on, from the bottom up. Those that only have to be placed wait
/// until something needs the pixels, and are then all drawn together: see [`draw_warps_at`].
pub(crate) struct Canvas {
    pub width: u32,
    pub height: u32,
    /// Logical dimensions never change during placement. A clear canvas can
    /// back only the clipped writes, even when the waiting budget forces a draw.
    window: Option<PxRect>,
    /// A compact nested frame can discover its own storage window at the
    /// first forced draw. Unlike a clip, this accounts for every write.
    bound_flush: bool,
    /// Exactly one backing store, or none on a clear canvas. Keep an immutable
    /// 8 bpc background shared until a draw actually needs a writable image.
    shared: Option<Arc<Vec<[u8; 4]>>>,
    px: Option<Vec<[u8; 4]>>,
    img: Option<Image>,
    waiting: Vec<Warp<Source>>,
    /// Bytes of the layers that wait.
    bytes: usize,
}

/// Writable rows of the current backing store, after pending draws.
pub(super) enum PointPixels<'a> {
    Bytes(&'a mut [[u8; 4]]),
    Floats(&'a mut [[f32; 4]]),
}

/// A byte canvas and any deferred layers above it. Consumers can finish
/// row pairs without expanding to float. Valid only during the render call.
pub struct ByteRows<'a> {
    size: (u32, u32),
    base: Option<&'a [[u8; 4]]>,
    waiting: &'a [Warp<Source>],
    to: Pack,
}

impl<'a> ByteRows<'a> {
    /// Borrow a complete premultiplied viewer image for the existing row sinks.
    pub(crate) fn preview(size: (u32, u32), bytes: &'a [u8], to: Pack) -> Option<Self> {
        let (w, h) = size;
        let (pixels, tail) = bytes.as_chunks::<4>();
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || !tail.is_empty() || (w as usize).checked_mul(h as usize)? != pixels.len() {
            return None;
        }
        Some(Self { size, base: Some(pixels), waiting: &[], to })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Packed fill colour for omitted columns. A populated base uses
    /// its first pixel, verified against both rows before omitting pixels.
    pub fn background(&self) -> [u8; 4] {
        let mut px = [self.base.and_then(|pixels| pixels.first().copied()).unwrap_or_default()];
        self.to.convert(&mut px);
        px[0]
    }

    /// Two tightly packed rows covering just the returned luma columns.
    /// The sides are even for 4:2:0. Other cells use [`Self::background`].
    pub fn draw_pair(&self, pair: usize, scratch: &mut Vec<[u8; 4]>) -> std::ops::Range<usize> {
        self.pair(pair, scratch, false)
    }

    /// As [`Self::draw_pair`], but allow omitted background columns even on
    /// a populated canvas. Fill them with [`Self::background`].
    pub fn draw_pair_compact(&self, pair: usize, scratch: &mut Vec<[u8; 4]>) -> std::ops::Range<usize> {
        self.pair(pair, scratch, true)
    }

    /// Two sorted, disjoint spans, each stored as two tightly packed rows.
    /// Empty spans take no storage. Fill all omitted cells with [`Self::background`].
    pub fn draw_pair_runs(&self, pair: usize, scratch: &mut Vec<[u8; 4]>) -> [std::ops::Range<usize>; 2] {
        let (w, h) = self.size();
        if w >= 256 && w.is_multiple_of(2) && pair < h as usize / 2 {
            let spans = if let Some(base) = self.base {
                let stride = 2 * w as usize;
                let pixels = &base[pair * stride..(pair + 1) * stride];
                effectcraft_raster::warp::draw_byte_pair_runs_over(self.waiting, 2 * pair, pixels, base[0], scratch)
            } else if self.waiting.len() >= 2 {
                effectcraft_raster::warp::draw_byte_pair_runs(self.waiting, 2 * pair, w as usize, scratch)
            } else {
                return [self.draw_pair_compact(pair, scratch), 0..0];
            };
            self.to.convert(scratch);
            return spans;
        }
        [self.draw_pair_compact(pair, scratch), 0..0]
    }

    fn pair(&self, pair: usize, scratch: &mut Vec<[u8; 4]>, compact: bool) -> std::ops::Range<usize> {
        let (w, h) = self.size();
        if w == 0 || pair >= h as usize / 2 || !w.is_multiple_of(2) {
            scratch.clear();
            return 0..0;
        }
        let cols = if let Some(base) = self.base {
            let stride = 2 * w as usize;
            let pixels = &base[pair * stride..(pair + 1) * stride];
            // Compare before packing. Deferred layers must blend with the
            // premultiplied base, including any nonuniform interior.
            if compact {
                effectcraft_raster::warp::draw_sparse_byte_pair_over(self.waiting, 2 * pair, pixels, base[0], scratch)
            } else {
                scratch.clear();
                scratch.extend_from_slice(pixels);
                effectcraft_raster::warp::draw_byte_pair_over(self.waiting, 2 * pair, scratch);
                0..w as usize
            }
        } else {
            effectcraft_raster::warp::draw_byte_pair(self.waiting, 2 * pair, scratch)
        };
        self.to.convert(scratch);
        cols
    }
}

/// Layers that may wait: they hold at most this part of a float canvas, as each would be freed once
/// it is drawn, and every band of rows looks at all of them.
const WAITING_PART: usize = 4;
const WAITING_LAYERS: usize = 512;

impl Canvas {
    /// A clear one.
    pub fn new(width: u32, height: u32) -> Canvas {
        Canvas { width, height, window: None, bound_flush: false, shared: None, px: None, img: None, waiting: Vec::new(), bytes: 0 }
    }

    pub(crate) fn compact(width: u32, height: u32) -> Canvas {
        Canvas { bound_flush: true, ..Self::new(width, height) }
    }

    pub fn clipped(width: u32, height: u32, rect: PxRect) -> Canvas {
        let mut canvas = Self::new(width, height);
        canvas.try_window(rect);
        canvas
    }

    fn try_window(&mut self, rect: PxRect) {
        if rect.within(self.width, self.height) {
            let area = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
            if area > 0 && area <= u64::from(self.width) * u64::from(self.height) / 4 {
                self.window = Some(rect);
            }
        }
    }

    fn storage(&self) -> (u32, u32, (u32, u32)) {
        match self.window {
            Some(r) => (r.x1 - r.x0, r.y1 - r.y0, (r.x0, r.y0)),
            None => (self.width, self.height, (0, 0)),
        }
    }

    /// A caller needs unrestricted writes or a different output rectangle.
    /// Only completed draws need moving. Pending layers still use global coordinates.
    fn expand_window(&mut self) {
        let Some(r) = self.window.take() else { return };
        let stride = self.width as usize;
        if let Some(part) = self.px.take() {
            self.px = Some(expanded(&part, r, stride, self.height as usize));
        } else if let Some(part) = self.img.take() {
            let data = expanded(&part.data, r, stride, self.height as usize);
            self.img = Some(Image { width: self.width, height: self.height, data });
        }
    }

    /// Finish outstanding draws at their original coordinates before treating
    /// the window as a standalone image.
    fn finish_window(&mut self, rect: PxRect) -> bool {
        if self.window != Some(rect) {
            self.expand_window();
            return false;
        }
        self.draw_waiting(None);
        (self.width, self.height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        self.window = None;
        true
    }

    pub fn of(img: Image) -> Canvas {
        let canvas = Self::new(img.width, img.height);
        Canvas { img: Some(img), ..canvas }
    }

    pub fn shared(width: u32, height: u32, px: Arc<Vec<[u8; 4]>>) -> Option<Canvas> {
        if width == 0 || height == 0 || (width as usize).checked_mul(height as usize)? != px.len() {
            return None;
        }
        Some(Canvas { shared: Some(px), ..Self::new(width, height) })
    }

    fn pixels(&self) -> usize {
        (self.width as usize).saturating_mul(self.height as usize)
    }

    /// Draw a layer on top, now or later.
    pub fn draw(&mut self, warp: Warp<Source>) {
        if self.window.is_some_and(|r| !warp.writes_inside([r.x0, r.y0, r.x1, r.y1])) {
            self.expand_window();
        }
        self.bytes = self.bytes.saturating_add(warp.bytes());
        self.waiting.push(warp);
        let canvas = self.pixels().saturating_mul(size_of::<effectcraft_raster::Px>());
        if self.bytes >= canvas / WAITING_PART || self.waiting.len() >= WAITING_LAYERS {
            // A large source can land on a tiny part of its destination.
            // Respect the normal source retention limit even in that case.
            if self.bound_flush
                && self.window.is_none()
                && self.img.is_none()
                && self.px.is_none()
                && self.shared.is_none()
                && let Some(r) = self.compact_bounds()
            {
                self.try_window(r);
            }
            self.draw_waiting(None);
        }
    }

    /// Draw the layers that wait. With `to`, bytes become those of the image they were.
    fn draw_waiting(&mut self, to: Option<Pack>) {
        let waiting = std::mem::take(&mut self.waiting);
        self.bytes = 0;
        if waiting.is_empty() && to.is_none() {
            return;
        }
        let (w, h, origin) = self.storage();
        if waiting.iter().all(Warp::draws_bytes) && self.img.is_none() && (self.shared.is_none() || to.is_some()) {
            let pixels = (w as usize).saturating_mul(h as usize);
            let base = self.shared.take();
            let px = self.px.get_or_insert_with(|| base.map_or_else(|| vec![[0; 4]; pixels], Arc::unwrap_or_clone));
            draw_warps_bytes_at(px, w, origin, &waiting, to);
        } else {
            draw_warps_at(self.as_image(), origin, &waiting);
        }
    }

    /// What was drawn so far, as an image.
    fn as_image(&mut self) -> &mut Image {
        let (w, h, _) = self.storage();
        let (px, base) = (self.px.take(), self.shared.take());
        self.img.get_or_insert_with(|| {
            if let Some(px) = base {
                let data = px.par_iter().with_min_len(4096).map(|p| expand_u8(*p)).collect();
                return Image { width: w, height: h, data };
            }
            let mut img = Image::new(w, h);
            if let Some(px) = px {
                img.data.par_iter_mut().zip(&px).with_min_len(4096).for_each(|(to, p)| *to = expand_u8(*p));
            }
            img
        })
    }

    /// A pointwise operation reads exactly the pixels it will replace.
    /// Retain the tile only when the caller uses the same canvas clip.
    pub(super) fn point_pixels(&mut self, clip: Option<PxRect>) -> (Option<PxRect>, PointPixels<'_>) {
        if self.window != clip {
            self.expand_window();
        }
        self.draw_waiting(None);
        let window = self.window;
        let pixels = match self {
            Self { px: Some(px), .. } => PointPixels::Bytes(px),
            other => PointPixels::Floats(&mut other.as_image().data),
        };
        (window, pixels)
    }

    /// All that was drawn so far, if it is kept in bytes.
    pub fn bytes(&mut self) -> Option<&mut [[u8; 4]]> {
        self.expand_window();
        self.draw_waiting(None);
        self.px.as_deref_mut()
    }

    /// Is every pixel (of `part`, when only that is drawn) opaque?
    pub fn is_opaque(&mut self, part: Option<PxRect>) -> bool {
        // A retained tile is not evidence for the full picture, and its
        // backing stride can differ from the canvas width.
        if self.window.is_some() {
            return false;
        }
        self.draw_waiting(None);
        let (w, h) = (self.width, self.height);
        let r = part.unwrap_or(PxRect { x0: 0, y0: 0, x1: w, y1: h }).clamp_to(w, h);
        if r.x0 >= r.x1 || r.y0 >= r.y1 {
            return false;
        }
        let stride = w as usize;
        let (rows, cols) = (r.y0 as usize * stride..r.y1 as usize * stride, r.x0 as usize..r.x1 as usize);
        if let Some(px) = &self.px {
            return px[rows].par_chunks(stride).all(|row| row[cols.clone()].iter().all(|p| p[3] == u8::MAX));
        }
        self.img.as_ref().is_some_and(|img| img.data[rows].par_chunks(stride).all(|row| row[cols.clone()].iter().all(|p| p[3].to_bits() == 1.0f32.to_bits())))
    }

    /// The image with all that was drawn so far.
    pub fn image(&mut self) -> &mut Image {
        self.expand_window();
        self.draw_waiting(None);
        self.as_image()
    }

    pub fn byte_rows(&self, to: Pack) -> Option<ByteRows<'_>> {
        (self.window.is_none() && self.img.is_none() && self.waiting.iter().all(Warp::draws_bytes)).then_some(ByteRows {
            size: (self.width, self.height),
            base: self.shared.as_deref().or(self.px.as_ref()).map(Vec::as_slice),
            waiting: &self.waiting,
            to,
        })
    }

    /// The bytes of [`Canvas::finish`]. The image need not exist for them, if all layers of an 8 bpc
    /// comp only had to be placed.
    pub fn pack(mut self, to: Pack) -> Vec<u8> {
        self.expand_window();
        let packed = self.waiting.iter().all(Warp::draws_bytes);
        if packed {
            self.use_bytes();
            self.draw_waiting(Some(to));
        }
        match self.px.take() {
            Some(px) if packed => px.into_flattened(),
            px => Canvas { px, ..self }.finish().packed(to),
        }
    }

    /// Seed a dirty span from transparent black or either byte backing.
    /// Keep the original coordinates for interpolation and seeded blends.
    fn byte_part(&self, r: PxRect, to: Option<Pack>) -> Option<Vec<[u8; 4]>> {
        if self.img.is_some() || !r.within(self.width, self.height) || r.x0 == r.x1 || !self.waiting.iter().all(Warp::draws_bytes) {
            return None;
        }
        let base = self.shared.as_deref().or(self.px.as_ref());
        let stride = self.width as usize;
        let left = r.x0 as usize;
        let width = (r.x1 - r.x0) as usize;
        let mut part = vec![[0; 4]; width * (r.y1 - r.y0) as usize];
        part.par_chunks_exact_mut(width).enumerate().for_each(|(i, dst)| {
            let y = r.y0 as usize + i;
            if let Some(base) = base {
                let start = y * stride + left;
                dst.copy_from_slice(&base[start..start + width]);
            }
            effectcraft_raster::warp::draw_byte_span_over(&self.waiting, y, left, dst);
            if let Some(to) = to {
                to.convert(dst);
            }
        });
        Some(part)
    }

    /// The bytes of [`Canvas::finish_part`].
    pub fn pack_part(mut self, r: PxRect, to: Pack) -> Vec<u8> {
        if self.finish_window(r) {
            return self.pack(to);
        }
        if let Some(part) = self.byte_part(r, Some(to)) {
            return part.into_flattened();
        }
        // Let finish_part rasterize a deferred float stack into the tile
        // before any draw_waiting call materializes a full canvas.
        self.finish_part(r).packed(to)
    }

    /// Keep the image in bytes if they hold all of it, for the layers that wait: those are then drawn
    /// faster.
    fn use_bytes(&mut self) {
        if !self.waiting.is_empty()
            && let Some(px) = self.img.as_ref().and_then(exact_bytes)
        {
            (self.px, self.img) = (Some(px), None);
        }
    }

    /// What can survive finishing this nested canvas. A previous flush may
    /// have drawn outside every pending warp, and byte access can change
    /// those pixels in place. Inspect the current backing before expansion.
    pub(crate) fn compact_bounds(&self) -> Option<PxRect> {
        if let Some(window) = self.window {
            return self.bound_flush.then_some(window);
        }
        if self.img.is_some() {
            return None;
        }
        let mut rect = if let Some(base) = self.px.as_ref().or(self.shared.as_deref()) {
            // A shared base with pending draws finishes in float, as does
            // a mixed-precision stack. Keep that exact full draw path.
            if (self.shared.is_some() && !self.waiting.is_empty()) || !self.waiting.iter().all(Warp::draws_bytes) {
                return None;
            }
            let [x0, y0, x1, y1] = Image::drawn_rect_u8(self.width, base);
            PxRect { x0, y0, x1, y1 }
        } else {
            PxRect { x0: 0, y0: 0, x1: 0, y1: 0 }
        };
        for warp in &self.waiting {
            let [x0, y0, x1, y1] = warp.write_bounds();
            rect = crate::layers::join_rect(rect, PxRect { x0, y0, x1, y1 });
        }
        Some(rect)
    }

    /// [`Canvas::finish`], only the pixels of `r`.
    pub fn finish_part(mut self, r: PxRect) -> Image {
        // Frame Mix or grid alignment may request a larger window. Finish
        // pending warps in canvas coordinates, then pad only to that window.
        if self.bound_flush && let Some(w) = self.window && w != r && self.finish_window(w) {
            return self.finish().crop(i64::from(r.x0) - i64::from(w.x0), i64::from(r.y0) - i64::from(w.y0), r.x1 - r.x0, r.y1 - r.y0);
        }
        if self.finish_window(r) {
            return self.finish();
        }
        let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
        let origin = (r.x0, r.y0);
        let mut part = if let Some(img) = self.img.take() {
            img.into_crop(i64::from(r.x0), i64::from(r.y0), w, h)
        } else if let Some(base) = self.shared.as_deref().or(self.px.as_ref()) {
            if !self.waiting.is_empty()
                && let Some(bytes) = self.byte_part(r, None)
            {
                let data = bytes.into_par_iter().with_min_len(4096).map(expand_u8).collect();
                return Image { width: w, height: h, data };
            }
            // Mixed-precision warps require a float backdrop. Expand only
            // the requested span, preserving the same per-layer quantization.
            let mut img = Image::new(w, h);
            let stride = self.width as usize;
            img.rows_mut().for_each(|(row, dst)| {
                let start = (r.y0 as usize + row) * stride + r.x0 as usize;
                for (p, b) in dst.iter_mut().zip(&base[start..start + w as usize]) {
                    *p = expand_u8(*b);
                }
            });
            img
        } else {
            return effectcraft_raster::warp::draw_warps_region(self.waiting, origin, (w, h));
        };
        if !self.waiting.is_empty() {
            draw_warps_at(&mut part, origin, &self.waiting);
        }
        part
    }

    pub fn finish(mut self) -> Image {
        std::mem::take(self.image())
    }
}

fn expanded<T: Copy + Default>(part: &[T], r: PxRect, stride: usize, height: usize) -> Vec<T> {
    let mut full = vec![T::default(); stride * height];
    let width = (r.x1 - r.x0) as usize;
    for (y, row) in part.chunks_exact(width).enumerate() {
        let start = (r.y0 as usize + y) * stride + r.x0 as usize;
        full[start..start + width].copy_from_slice(row);
    }
    full
}

/// The pixels of an 8 bpc image in bytes; `None` if there is one they don't hold.
pub(crate) fn exact_bytes(img: &Image) -> Option<Vec<[u8; 4]>> {
    let mut px = vec![[0; 4]; img.data.len()];
    let same = px.par_chunks_mut(4096).zip(img.data.par_chunks(4096)).all(|(to, from)| {
        let mut same = true;
        for (to, p) in to.iter_mut().zip(from) {
            *to = quantize_px_u8(*p);
            same &= expand_u8(*to) == *p;
        }
        same
    });
    same.then_some(px)
}

#[test]
fn compact_precomp_reads_current_bytes_including_colour_under_zero_alpha() {
    let mut canvas = Canvas::new(513, 257);
    canvas.px = Some(vec![[0; 4]; 513 * 257]);
    for i in [0, 513 * 257 - 1, 113 * 513 + 51] {
        let pixels = canvas.bytes().unwrap();
        pixels.fill([0; 4]);
        pixels[i] = [0, 0, 1, 0];
        let rect = canvas.compact_bounds().unwrap();
        let (x, y) = ((i % 513) as u32, (i / 513) as u32);
        assert_eq!(rect, PxRect { x0: x, y0: y, x1: x + 1, y1: y + 1 });
    }
    canvas.bytes().unwrap().fill([0; 4]);
    let empty = canvas.compact_bounds().unwrap();
    assert!(empty.x0 == empty.x1 && empty.y0 == empty.y1);
}

#[test]
fn compact_rows_require_the_entire_raw_pair_to_match_the_background() {
    let width = 34;
    let fill = [37, 61, 80, 119];
    let mut pixels = vec![fill; 6 * width];
    // The last pixel of the second row lies beyond four complete blocks.
    pixels[2 * width - 1][2] = 0;
    // Uniform, but different from the fill used by the output planes.
    pixels[2 * width..4 * width].fill([13, 27, 40, 91]);
    let canvas = Canvas::shared(width as u32, 6, Arc::new(pixels)).unwrap();
    let rows = canvas.byte_rows(Pack::Over([0.8, 0.2, 0.3])).unwrap();
    let (mut full, mut compact) = (Vec::new(), Vec::new());
    for i in 0..3 {
        assert_eq!(rows.draw_pair(i, &mut full), 0..width);
        let cols = rows.draw_pair_compact(i, &mut compact);
        if i == 2 {
            assert!(cols.is_empty() && compact.is_empty());
            assert!(full.iter().all(|p| *p == rows.background()));
        } else {
            assert_eq!(cols, 0..width);
            assert_eq!(compact, full);
        }
    }
}

/// A partial draw can start from transparent pixels, either byte store,
/// or the float result of an earlier matte or adjustment.
#[test]
fn finishing_a_span_matches_finishing_the_entire_deferred_canvas() {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::warp::{Known, Planned, WarpOpts};

    let (w, h) = (97, 65);
    let rect = PxRect { x0: 13, y0: 11, x1: 32, y1: 26 };
    let bytes: Vec<_> = (0..w * h).map(|i| [(i % 73) as u8, (i % 5) as u8, 7, 111]).collect();
    let mut source = Image::new(27, 15);
    for (i, p) in source.data.iter_mut().enumerate() {
        *p = if i % 5 == 0 { [0.0; 4] } else { [0.1, 0.13, (i % 9) as f32 / 18.0, 0.6] };
    }
    let layer = Arc::new(Buf { img: source, scale: 1.0, offset: [0.0; 2] });
    for backdrop in ["clear", "owned", "shared", "float"] {
        for levels in [Some(255.0), Some(32768.0), None] {
            let build = || {
                let mut canvas = match backdrop {
                    "owned" => Canvas { px: Some(bytes.clone()), ..Canvas::new(w, h) },
                    "shared" => Canvas::shared(w, h, Arc::new(bytes.clone())).unwrap(),
                    "float" => Canvas::of(Image::filled(w, h, [-0.25, 1.25, 0.3, 0.7])),
                    _ => Canvas::new(w, h),
                };
                for (mode, x, y, depth) in [(BlendMode::Normal, 7.0, 9.0, Some(255.0)), (BlendMode::Dissolve, 19.5, 13.25, levels)] {
                    let opts = WarpOpts { mode, seed: 713, ..Default::default() };
                    let known = Known { bytes: || None, clear: || None };
                    let matrix = Mat3::translate(vec2(x, y));
                    let Planned::Later(warp) = Warp::plan((w, h), Source(layer.clone()), known, &matrix, &opts, depth) else {
                        panic!("the test placement must be deferred")
                    };
                    canvas.draw(*warp);
                }
                assert!(!canvas.waiting.is_empty());
                canvas
            };
            let full = build().finish();
            let expected = full.crop(13, 11, 19, 15);
            let part = build().finish_part(rect);
            assert_eq!((part.width, part.height), (expected.width, expected.height));
            let bits = |img: &Image| img.data.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
            assert_eq!(bits(&part), bits(&expected), "{backdrop}, {levels:?}");
            for to in [Pack::Straight, Pack::Premultiplied, Pack::Alpha, Pack::Over([0.2, 0.5, 0.8])] {
                assert_eq!(build().pack_part(rect, to), expected.packed(to), "{backdrop}, {levels:?}, {to:?}");
            }
        }
    }
}

#[test]
fn sparse_rows_reconstruct_flushed_and_shared_translucent_bases() {
    let width = 130;
    let mut pixels = vec![[37, 61, 80, 119]; 6 * width];
    pixels[2 * width + 65][0] += 1;
    pixels[6 * width - 1][3] += 1;
    let shared = Canvas::shared(width as u32, 6, Arc::new(pixels.clone())).unwrap();
    let mut flushed = Canvas::new(width as u32, 6);
    flushed.px = Some(pixels);
    for canvas in [shared, flushed] {
        for to in [Pack::Over([0.1, 0.8, 0.3]), Pack::Premultiplied, Pack::Alpha] {
            let rows = canvas.byte_rows(to).unwrap();
            let mut full = Vec::new();
            let mut sparse = Vec::new();
            for pair in [2, 0, 1, 2] {
                rows.draw_pair(pair, &mut full);
                let cols = rows.draw_pair_compact(pair, &mut sparse);
                assert_eq!(sparse.len(), 2 * cols.len());
                assert_eq!(cols.is_empty(), pair == 0);
                assert!(cols.len() < width && cols.start.is_multiple_of(2) && cols.end.is_multiple_of(2));
                let mut restored = vec![rows.background(); 2 * width];
                if !cols.is_empty() {
                    for (row, src) in restored.chunks_exact_mut(width).zip(sparse.chunks_exact(cols.len())) {
                        row[cols.clone()].copy_from_slice(src);
                    }
                }
                assert_eq!(restored, full);
            }
        }
    }
}

#[test]
fn backed_runs_keep_both_rows_and_a_single_deferred_layer_across_a_wide_gap() {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::WarpOpts;
    use effectcraft_raster::warp::{Known, Planned};

    // The half-width is odd. Include a change at the end of the short
    // block on row two and a dense pair between two sparse draws.
    let width = 1026;
    let mut base = vec![[21, 17, 59, 101]; width * 8];
    base[7][0] += 1;
    base[2 * width - 1][3] += 1;
    base[2 * width..4 * width].fill([15, 14, 23, 60]);
    base[5 * width + 13][2] += 1;
    let size = (width as u32, 8);
    let mut canvas = Canvas::shared(size.0, size.1, Arc::new(base)).unwrap();
    let source = Arc::new(Buf { img: Image::filled(13, 3, [0.35, 0.08, 0.25, 0.63]), scale: 1.0, offset: [0.0; 2] });
    let opts = WarpOpts { mode: BlendMode::Dissolve, seed: 457, opacity: 0.85, ..Default::default() };
    let at = Mat3::translate(vec2(992.5, 3.25)) * Mat3::rotate_deg(9.0);
    let known = Known { bytes: || None, clear: || None };
    let Planned::Later(warp) = Warp::plan(size, Source(source), known, &at, &opts, Some(255.0)) else { panic!("expected deferred placement") };
    canvas.draw(*warp);
    for to in [Pack::Premultiplied, Pack::Alpha, Pack::Over([0.8, 0.1, 0.3])] {
        let rows = canvas.byte_rows(to).unwrap();
        let (mut full, mut scratch) = (Vec::new(), Vec::new());
        for pair in [2, 1, 0, 3, 2] {
            rows.draw_pair(pair, &mut full);
            let [a, b] = rows.draw_pair_runs(pair, &mut scratch);
            if pair == 0 || pair == 2 {
                assert!(!a.is_empty() && !b.is_empty() && a.end < b.start);
                assert!(scratch.len() * 10 < full.len());
            }
            let (left, right) = scratch.split_at(2 * a.len());
            let mut restored = vec![rows.background(); 2 * width];
            for (cols, pixels) in [(a, left), (b, right)] {
                assert!(cols.start.is_multiple_of(2) && cols.end.is_multiple_of(2));
                assert_eq!(pixels.len(), 2 * cols.len());
                for (dst, src) in restored.chunks_exact_mut(width).zip(pixels.chunks_exact(cols.len().max(1))) {
                    dst[cols.clone()].copy_from_slice(src);
                }
            }
            assert_eq!(restored, full);
        }
    }
}

#[test]
fn packed_damage_keeps_the_backdrop_and_dissolve_phase_across_odd_edges() {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::WarpOpts;
    use effectcraft_raster::warp::{Known, Planned};

    let size = (113, 63);
    let mut base = vec![[21, 17, 59, 101]; 113 * 63];
    for (i, px) in base.iter_mut().enumerate() {
        px[0] = (i % 89) as u8;
    }
    let base = Arc::new(base);
    let source = Arc::new(Buf { img: Image::filled(23, 13, [0.35, 0.08, 0.25, 0.63]), scale: 1.0, offset: [0.0; 2] });
    let opts = WarpOpts { mode: BlendMode::Dissolve, seed: 457, opacity: 0.85, ..Default::default() };
    let at = Mat3::translate(vec2(91.5, 49.25)) * Mat3::rotate_deg(9.0);
    for levels in [Some(255.0), None] {
        let draw = |backdrop| {
            let mut canvas = Canvas::new(size.0, size.1);
            match backdrop {
                1 => canvas.px = Some((*base).clone()),
                2 => canvas.shared = Some(Arc::clone(&base)),
                _ => {}
            }
            let known = Known { bytes: || None, clear: || None };
            let Planned::Later(warp) = Warp::plan(size, Source(Arc::clone(&source)), known, &at, &opts, levels) else { panic!("expected a deferred warp") };
            canvas.draw(*warp);
            canvas
        };
        for backdrop in 0..=2 {
            let full = draw(backdrop).finish();
            for r in [PxRect { x0: 95, y0: 51, x1: 113, y1: 63 }, PxRect { x0: 5, y0: 3, x1: 12, y1: 8 }] {
                let part = full.crop(i64::from(r.x0), i64::from(r.y0), r.x1 - r.x0, r.y1 - r.y0);
                for to in [Pack::Straight, Pack::Premultiplied, Pack::Alpha, Pack::Over([0.8, 0.1, 0.3])] {
                    let canvas = draw(backdrop);
                    let expected = part.packed(to);
                    if levels.is_some() {
                        assert_eq!(canvas.byte_part(r, Some(to)).unwrap().into_flattened(), expected);
                    }
                    assert_eq!(canvas.pack_part(r, to), expected);
                }
            }
        }
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::warp::{Known, Planned, WarpOpts};

    const SIZE: (u32, u32) = (159, 107);
    const WINDOW: PxRect = PxRect { x0: 37, y0: 19, x1: 100, y1: 68 };

    fn draw(canvas: &mut Canvas, clip: Option<PxRect>, levels: Option<f32>, dissolve: bool) {
        // Each source independently exceeds the waiting budget. Use a gradient
        // so a local-coordinate sampling error cannot pass on uniform colour.
        let mut img = Image::new(SIZE.0, SIZE.1);
        for (i, pixel) in img.data.iter_mut().enumerate() {
            *pixel = [(i % 101) as f32 / 200.0, (i % 71) as f32 / 128.0, 0.2, 0.6];
        }
        let source = Source(Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 }));
        let known = Known { bytes: || None, clear: || None };
        let mode = if dissolve { BlendMode::DancingDissolve } else { BlendMode::Normal };
        let opts = WarpOpts { mode, seed: 83, opacity: 0.72, clip: clip.map(PxRect::to_rect), ..Default::default() };
        let m = Mat3::translate(vec2(7.25, -6.75)) * Mat3::rotate_deg(11.0) * Mat3::scale(vec2(0.83, 1.32));
        let Planned::Later(warp) = Warp::plan(SIZE, source, known, &m, &opts, levels) else { panic!("expected affine draw") };
        canvas.draw(*warp);
    }

    #[test]
    fn compact_flush_pads_to_the_other_sample_or_expands_for_a_late_write() {
        let union = PxRect { x0: 12, y0: 5, x1: 131, y1: 92 };
        for levels in [Some(255.0), Some(32768.0), None] {
            for late in [false, true] {
                let mut small = Canvas::compact(SIZE.0, SIZE.1);
                let mut full = Canvas::new(SIZE.0, SIZE.1);
                for canvas in [&mut small, &mut full] {
                    draw(canvas, Some(WINDOW), levels, false);
                    draw(canvas, Some(WINDOW), levels, true);
                }
                let (w, h, _) = small.storage();
                assert!(w < SIZE.0 && h < SIZE.1);
                if late {
                    for canvas in [&mut small, &mut full] {
                        draw(canvas, None, levels, false);
                    }
                    assert_eq!(small.finish().data, full.finish().data);
                } else {
                    let expected = full.finish().crop(i64::from(union.x0), i64::from(union.y0), union.x1 - union.x0, union.y1 - union.y0);
                    assert_eq!(small.finish_part(union).data, expected.data);
                }
            }
        }
    }

    #[test]
    fn early_draws_reuse_only_the_odd_window_and_keep_global_sampling() {
        for levels in [Some(255.0), Some(32768.0), None] {
            let render = |small| {
                let mut canvas = if small { Canvas::clipped(SIZE.0, SIZE.1, WINDOW) } else { Canvas::new(SIZE.0, SIZE.1) };
                let clip = small.then_some(WINDOW);
                draw(&mut canvas, clip, Some(255.0), false);
                if small {
                    assert_eq!(canvas.px.as_ref().unwrap().len(), 63 * 49);
                }
                draw(&mut canvas, clip, levels, true);
                if small {
                    let count = canvas.img.as_ref().map_or_else(|| canvas.px.as_ref().unwrap().len(), |img| img.data.len());
                    assert_eq!(count, 63 * 49);
                }
                canvas
            };
            let reference = render(false).finish().crop(37, 19, 63, 49);
            let actual = render(true).finish_part(WINDOW);
            assert!(actual == reference);
            for to in [Pack::Straight, Pack::Over([0.1, 0.3, 0.4]), Pack::Alpha] {
                assert_eq!(render(true).pack_part(WINDOW, to), reference.packed(to));
            }
        }
    }

    #[test]
    fn full_access_recovers_the_transparent_exterior_before_unclipped_writes() {
        for levels in [Some(255.0), None] {
            let mut small = Canvas::clipped(SIZE.0, SIZE.1, WINDOW);
            let mut full = Canvas::new(SIZE.0, SIZE.1);
            for canvas in [&mut small, &mut full] {
                draw(canvas, Some(WINDOW), levels, false);
            }
            assert!(small.byte_rows(Pack::Straight).is_none());
            if levels.is_some() {
                assert_eq!(small.bytes().unwrap(), full.bytes().unwrap());
            }
            for canvas in [&mut small, &mut full] {
                draw(canvas, None, levels, true);
            }
            assert!(small.finish() == full.finish());
        }
    }
}
