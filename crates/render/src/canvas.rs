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
    /// Exactly one backing store, or none on a clear canvas. Keep an immutable
    /// 8 bpc background shared until a draw actually needs a writable image.
    shared: Option<Arc<Vec<[u8; 4]>>>,
    px: Option<Vec<[u8; 4]>>,
    img: Option<Image>,
    waiting: Vec<Warp<Source>>,
    /// Bytes of the layers that wait, which drawing them would free.
    bytes: usize,
    /// Bytes of those the layer cache keeps in any case.
    kept: usize,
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

/// A cell-aligned pair of premultiplied byte spans at canvas column `x`.
pub struct ByteRun<'a> {
    pub x: usize,
    pub top: &'a [[u8; 4]],
    pub bottom: &'a [[u8; 4]],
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
        let mut px = [self.raw_background()];
        self.to.convert(&mut px);
        px[0]
    }

    fn raw_background(&self) -> [u8; 4] {
        self.base.and_then(|pixels| pixels.first().copied()).unwrap_or_default()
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
        let runs = self.raw_runs(pair, scratch);
        self.to.convert(scratch);
        runs
    }

    /// For a sink that can composite during conversion. Borrow an untouched
    /// base directly, otherwise draw into scratch without packing it first.
    /// Gaps (including empty runs) use the already packed `background()`.
    pub fn over_pair_runs<'b>(&'b self, pair: usize, scratch: &'b mut Vec<[u8; 4]>) -> Option<([f32; 3], [ByteRun<'b>; 2])> {
        let Pack::Over(bg) = self.to else { return None };
        let (w, h) = self.size();
        if w == 0 || !w.is_multiple_of(2) || pair >= h as usize / 2 {
            return None;
        }
        if let Some(base) = self.base {
            let width = w as usize;
            let pixels = &base[2 * pair * width..2 * (pair + 1) * width];
            if let Some(spans) = effectcraft_raster::warp::borrowed_byte_runs(self.waiting, 2 * pair, pixels, base[0]) {
                let (a, b) = pixels.split_at(width);
                return Some((bg, spans.map(|cols| ByteRun { x: cols.start, top: &a[cols.clone()], bottom: &b[cols] })));
            }
        }
        let [a, b] = self.raw_runs(pair, scratch);
        let (left, right) = scratch.split_at(2 * a.len());
        // Drawing can leave wide transparent margins. Slice both rows in
        // place, without compacting one across the other or the next run.
        let fill = self.raw_background();
        let runs = [(a, left), (b, right)].map(|(cols, pixels)| {
            let (top, bottom) = pixels.split_at(cols.len());
            let span = effectcraft_raster::warp::byte_pair_content(pixels, fill);
            ByteRun { x: cols.start + span.start, top: &top[span.clone()], bottom: &bottom[span] }
        });
        Some((bg, runs))
    }

    fn raw_runs(&self, pair: usize, scratch: &mut Vec<[u8; 4]>) -> [std::ops::Range<usize>; 2] {
        let (w, h) = self.size();
        if w >= 256 && w.is_multiple_of(2) && pair < h as usize / 2 {
            if let Some(base) = self.base {
                let stride = 2 * w as usize;
                let pixels = &base[pair * stride..(pair + 1) * stride];
                return effectcraft_raster::warp::draw_byte_pair_runs_over(self.waiting, 2 * pair, pixels, base[0], scratch);
            }
            if self.waiting.len() >= 2 {
                return effectcraft_raster::warp::draw_byte_pair_runs(self.waiting, 2 * pair, w as usize, scratch);
            }
        }
        [self.raw_pair(pair, scratch, true), 0..0]
    }

    fn pair(&self, pair: usize, scratch: &mut Vec<[u8; 4]>, compact: bool) -> std::ops::Range<usize> {
        let cols = self.raw_pair(pair, scratch, compact);
        self.to.convert(scratch);
        cols
    }

    fn raw_pair(&self, pair: usize, scratch: &mut Vec<[u8; 4]>, compact: bool) -> std::ops::Range<usize> {
        let (w, h) = self.size();
        if w == 0 || pair >= h as usize / 2 || !w.is_multiple_of(2) {
            scratch.clear();
            return 0..0;
        }
        if let Some(base) = self.base {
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
        }
    }
}

/// Layers that may wait: they hold at most this part of a float canvas, as each would be freed once
/// it is drawn, and every band of rows looks at all of them.
const WAITING_PART: usize = 4;
/// Drawing a layer the cache keeps frees nothing, so a full-size background need not force out a
/// canvas of its own. Still bounded, in float canvases: the cache may drop them meanwhile.
const WAITING_KEPT: usize = 4;
const WAITING_LAYERS: usize = 512;

impl Canvas {
    /// A clear one.
    pub fn new(width: u32, height: u32) -> Canvas {
        Canvas { width, height, window: None, shared: None, px: None, img: None, waiting: Vec::new(), bytes: 0, kept: 0 }
    }

    pub fn clipped(width: u32, height: u32, rect: PxRect) -> Canvas {
        let mut canvas = Self::new(width, height);
        if rect.within(width, height) {
            let area = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
            if area > 0 && area <= u64::from(width) * u64::from(height) / 4 {
                canvas.window = Some(rect);
            }
        }
        canvas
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

    /// Draw a layer on top, now or later. `kept`: the layer cache holds its source too.
    pub fn draw(&mut self, warp: Warp<Source>, kept: bool) {
        if self.window.is_some_and(|r| !warp.writes_inside([r.x0, r.y0, r.x1, r.y1])) {
            self.expand_window();
        }
        let shared = if kept { warp.source_bytes() } else { 0 };
        self.kept = self.kept.saturating_add(shared);
        self.bytes = self.bytes.saturating_add(warp.bytes().saturating_sub(shared));
        self.waiting.push(warp);
        let canvas = self.pixels().saturating_mul(size_of::<effectcraft_raster::Px>());
        if self.bytes >= canvas / WAITING_PART || self.kept > canvas.saturating_mul(WAITING_KEPT) || self.waiting.len() >= WAITING_LAYERS {
            self.draw_waiting(None);
        }
    }

    /// Draw the layers that wait. With `to`, bytes become those of the image they were.
    fn draw_waiting(&mut self, to: Option<Pack>) {
        let waiting = std::mem::take(&mut self.waiting);
        (self.bytes, self.kept) = (0, 0);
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

    /// Resolve the backdrop without expanding it. The image starts at the
    /// returned origin, so only operations local to this clip may use it.
    pub(crate) fn window_image(&mut self, clip: Option<PxRect>) -> Option<(PxRect, &mut Image)> {
        let rect = self.window.filter(|&r| Some(r) == clip)?;
        self.draw_waiting(None);
        Some((rect, self.as_image()))
    }

    /// A pointwise operation reads exactly the pixels it will replace.
    /// Retain the tile only when the caller uses the same canvas clip.
    pub(super) fn point_pixels(&mut self, clip: Option<PxRect>) -> (Option<PxRect>, PointPixels<'_>) {
        if self.window != clip {
            self.expand_window();
        }
        // A prepared backdrop holds exact 8 bpc pixels. Detach before
        // flushing byte warps so the grade and movie sink can keep bytes.
        // A pending full-precision draw still needs the float path.
        if self.shared.is_some() && self.waiting.iter().all(Warp::draws_bytes) {
            self.px = self.shared.take().map(Arc::unwrap_or_clone);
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
    pub fn pack(self, to: Pack) -> Vec<u8> {
        self.pack_with_image(to, |_| None).unwrap_or_else(std::convert::identity)
    }

    /// Offer only the image the normal packer would flatten. Keep the existing
    /// byte draw first, including exact float backdrops with deferred byte warps.
    pub fn pack_with_image<T>(mut self, to: Pack, consume: impl FnOnce(&Image) -> Option<T>) -> Result<T, Vec<u8>> {
        self.expand_window();
        let packed = self.waiting.iter().all(Warp::draws_bytes);
        if packed {
            self.use_bytes();
            self.draw_waiting(Some(to));
        }
        match self.px.take() {
            Some(px) if packed => Err(px.into_flattened()),
            px => {
                let img = Canvas { px, ..self }.finish();
                consume(&img).ok_or_else(|| img.packed(to))
            }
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

    /// [`Canvas::finish`], only the pixels of `r`.
    pub fn finish_part(mut self, r: PxRect) -> Image {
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
fn surface_runs_borrow_separated_preview_pixels_without_flattening_or_copying() {
    let width = 514;
    let mut base = vec![[21, 17, 59, 101]; 2 * width];
    base[7][0] += 1;
    base[2 * width - 1][3] += 1;
    let to = Pack::Over([0.2, 0.5, 0.7]);
    let rows = ByteRows::preview((width as u32, 2), base.as_flattened(), to).unwrap();
    let mut scratch = Vec::new();
    let (_, [left, right]) = rows.over_pair_runs(0, &mut scratch).unwrap();
    assert!(left.x + left.top.len() < right.x);
    assert!(std::ptr::eq(&left.top[7 - left.x], &base[7]));
    assert!(std::ptr::eq(right.bottom.last().unwrap(), &base[2 * width - 1]));
    assert!(scratch.is_empty());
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
                    canvas.draw(*warp, false);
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

/// Full-size sources the cache keeps wait together, and draw what they draw one by one.
#[test]
fn cached_full_size_layers_wait_and_draw_the_same() {
    use effectcraft_color::BlendMode;
    use effectcraft_geom::{Mat3, vec2};
    use effectcraft_raster::warp::{Known, Planned, WarpOpts};

    let (w, h) = (97, 65);
    let mut img = Image::new(w, h);
    for (i, p) in img.data.iter_mut().enumerate() {
        *p = if i % 7 < 3 { [0.0; 4] } else { [0.11, 0.2, (i % 53) as f32 / 90.0, 0.6] };
    }
    let source = Arc::new(Buf { img, scale: 1.0, offset: [0.0; 2] });
    let build = |kept: bool, layers: usize| {
        let mut canvas = Canvas::new(w, h);
        for i in 0..layers {
            let mode = if i % 2 == 0 { BlendMode::Normal } else { BlendMode::Add };
            let m = Mat3::translate(vec2(i as f64 * 1.25, 3.0)) * Mat3::rotate_deg(i as f64 * 9.0);
            let known = Known { bytes: || None, clear: || None };
            let opts = WarpOpts { mode, ..Default::default() };
            let Planned::Later(warp) = Warp::plan((w, h), Source(source.clone()), known, &m, &opts, Some(255.0)) else { panic!("expected a deferred warp") };
            canvas.draw(*warp, kept);
        }
        canvas
    };
    assert!(build(false, 1).waiting.is_empty());
    assert_eq!(build(true, 3).waiting.len(), 3);
    // What they hold stays bounded even so.
    assert!(build(true, 40).waiting.len() < 10);
    let rect = PxRect { x0: 13, y0: 11, x1: 90, y1: 60 };
    let to = Pack::Over([0.2, 0.5, 0.8]);
    for layers in [3, 40] {
        assert_eq!(build(true, layers).pack_part(rect, to), build(false, layers).pack_part(rect, to));
        assert_eq!(build(true, layers).pack(to), build(false, layers).pack(to));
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
    canvas.draw(*warp, false);
    for to in [Pack::Premultiplied, Pack::Alpha, Pack::Over([0.8, 0.1, 0.3])] {
        let rows = canvas.byte_rows(to).unwrap();
        let (mut full, mut scratch) = (Vec::new(), Vec::new());
        for pair in [2, 1, 0, 3, 2] {
            rows.draw_pair(pair, &mut full);
            if let Some((bg, runs)) = rows.over_pair_runs(pair, &mut scratch) {
                let mut restored = vec![rows.background(); 2 * width];
                for run in runs {
                    for (dst, src) in restored.chunks_exact_mut(width).zip([run.top, run.bottom]) {
                        let active = &mut dst[run.x..run.x + src.len()];
                        active.copy_from_slice(src);
                        Pack::Over(bg).convert(active);
                    }
                }
                assert_eq!(restored, full);
            }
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
            canvas.draw(*warp, false);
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
        canvas.draw(*warp, false);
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
