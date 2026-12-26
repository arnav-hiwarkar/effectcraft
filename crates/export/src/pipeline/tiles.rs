//! Exact CPU movie tiles for translated solid layers. A tile is a run
//! of identical 2×2 cells in both axes, not an estimate from sampled pixels.

use std::sync::Arc;

use effectcraft_project::render_queue::Channels;
use effectcraft_project::{BitDepth, Comp};
use effectcraft_raster::yuv::surface::Format as SurfaceFormat;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use effectcraft_raster::{Image, dither_over_at, over_pixel, uniform_dither_over};
use effectcraft_render::color::Pipe;

use super::{Cx, Last, Proof};
use crate::cert::{Card, Paint, cards};
use crate::encode::{ByteSurface, Input, Pixels};

/// Byte-derived Ten and native Main10 have different rounding. Keep them
/// separate even though both end up in low-aligned u16 planes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Bytes(Yuv420),
    Dithered(Yuv420),
    Main10(bool),
    ByteSurface(ByteSurface),
    DeepSurface(SurfaceFormat),
}

impl Mode {
    fn new(depth: BitDepth, input: Input) -> Option<Self> {
        match (depth, input) {
            (BitDepth::Bpc8, Input::ByteSurface(layout)) => Some(Self::ByteSurface(layout)),
            (BitDepth::Bpc16 | BitDepth::Bpc32, Input::Surface { format, .. }) if format != (SurfaceFormat::Nv12 { dither: false }) => {
                Some(Self::DeepSurface(format))
            }
            (BitDepth::Bpc8, Input::Yuv420(to)) if !to.dither => Some(Self::Bytes(to)),
            (BitDepth::Bpc16 | BitDepth::Bpc32, Input::Yuv420(to)) => Some(Self::Dithered(to)),
            (BitDepth::Bpc16 | BitDepth::Bpc32, Input::Main10 { share_with_gop }) => Some(Self::Main10(share_with_gop)),
            _ => None,
        }
    }

    fn accepts(self, pixels: &Pixels, w: u32, h: u32) -> bool {
        match (self, pixels) {
            (Self::Bytes(to) | Self::Dithered(to), Pixels::Yuv420(mode, frame)) => {
                to == *mode && (to.codes == Codes420::Ten) == matches!(frame, Frame420::Bits10(_)) && frame.fits(w, h)
            }
            (Self::Main10(false), Pixels::Yuv420(mode, Frame420::Bits10(p))) => *mode == Yuv420::from(Codes420::Ten) && p.fits(w, h),
            (Self::Main10(true), Pixels::Hevc10(p)) => p.fits(w, h),
            (Self::ByteSurface(layout), Pixels::ByteSurface(actual, bytes)) => layout == *actual && layout.byte_len(w, h) == Some(bytes.len()),
            (Self::DeepSurface(format), Pixels::Surface(actual, bytes)) => {
                let layout = if format == SurfaceFormat::P010Le { ByteSurface::P010Le } else { ByteSurface::Nv12 };
                format == *actual && layout.byte_len(w, h) == Some(bytes.len())
            }
            _ => false,
        }
    }
}

/// In chroma coordinates. An odd pixel edge splits one cell internally.
/// Isolate that cell by inserting *both* neighbouring boundaries. Include
/// the old edges too, or a vacated card could disappear inside a clean run.
struct Grid {
    x: Vec<usize>,
    y: Vec<usize>,
}

impl Grid {
    // Two poses × 16 layers × two edges × two cuts, plus one interval.
    const MAX_CELLS: usize = 129 * 129;

    fn new(w: u32, h: u32, old: &[Card], now: &[Card]) -> Self {
        let axis = |end: u32, edges: fn(&Card) -> [u32; 2], varies: fn(&Card) -> bool| {
            let mut cuts = vec![0, end as usize / 2];
            for card in old.iter().chain(now) {
                let bounds = edges(card);
                for edge in bounds {
                    cuts.extend([(edge / 2) as usize, edge.div_ceil(2) as usize]);
                }
                if varies(card) {
                    cuts.extend((bounds[0] / 2) as usize..bounds[1].div_ceil(2) as usize);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            cuts
        };
        Self {
            x: axis(w, |c| [c.rect.x0, c.rect.x1], |c| matches!(c.paint, Paint::Row(_))),
            y: axis(h, |c| [c.rect.y0, c.rect.y1], |c| matches!(c.paint, Paint::Column(_))),
        }
    }

    /// Each output cell has exactly the same four layer memberships as its
    /// representative. Keep transparent canvas pixels for the real RGB packer.
    fn image(&self, now: &[Card], pipe: Pipe) -> Image {
        // Video-disabled mattes still split the grid and supply samples.
        // Resolve links once per pose, including forward references.
        let layers: Vec<_> = now
            .iter()
            .rev()
            .filter(|card| card.visible)
            .map(|card| {
                let matte = card.isolation.as_ref().and_then(|iso| iso.matte).and_then(|tm| now.iter().find(|m| m.id == tm.layer));
                (card, matte)
            })
            .collect();
        let mut img = Image::new(2 * (self.x.len() - 1) as u32, 2 * (self.y.len() - 1) as u32);
        for (j, row) in img.data.chunks_exact_mut(img.width as usize).enumerate() {
            let y = (2 * self.y[j / 2] + j % 2) as u32;
            for (i, pixel) in row.iter_mut().enumerate() {
                let x = (2 * self.x[i / 2] + i % 2) as u32;
                // Round after each layer, even if the
                // encoder ultimately wants fewer bits than the project.
                for &(card, matte) in &layers {
                    let Some(mut src) = card.sample(x, y) else { continue };
                    if let Some(iso) = &card.isolation {
                        if let Some(tm) = iso.matte {
                            // Outside an active matte (or outside its trim)
                            // inverted coverage still acts across the fill.
                            let q = matte.and_then(|m| m.sample(x, y)).unwrap_or([0.0; 4]);
                            effectcraft_render::apply_matte_pixel(&mut src, q, tm.kind);
                        }
                        if iso.preserve {
                            src = src.map(|c| c * pixel[3]);
                        }
                        if src[3] <= 0.0 {
                            continue;
                        }
                        src = src.map(|c| c * iso.opacity);
                        // Screen still reads the backdrop at full coverage.
                        // Neither admitted mode uses the noise argument.
                        *pixel = pipe.quantize_px(effectcraft_color::blend_pixel(iso.mode, *pixel, src, 0.5));
                    } else {
                        *pixel = if src[3] == 1.0 { src } else { pipe.quantize_px(over_pixel(*pixel, src)) };
                    }
                }
            }
        }
        img
    }

    /// A coordinate-dependent byte in any phase requires individual cells.
    /// Split both axes of that tile. Include the previous pose: an old dither
    /// pattern can agree at the origin and still need erasing elsewhere.
    fn refine(&mut self, current: &Image, previous: Option<&Image>, bg: [f32; 3]) -> Option<bool> {
        let mut split_x = vec![false; self.x.len() - 1];
        let mut split_y = vec![false; self.y.len() - 1];
        let stride = current.width as usize;
        for img in previous.into_iter().chain([current]) {
            for (index, &p) in img.data.iter().enumerate() {
                if !uniform_dither_over(p, bg) {
                    split_x[index % stride / 2] = true;
                    split_y[index / stride / 2] = true;
                }
            }
        }
        let count = |axis: &[usize], split: &[bool]| -> usize {
            axis.windows(2).zip(split).map(|(pair, &all)| if all { pair[1] - pair[0] } else { 1 }).sum()
        };
        let cols = count(&self.x, &split_x);
        let rows = count(&self.y, &split_y);
        // Cap the Cartesian product before allocating, even for disjoint
        // one-pixel strips. Dense dither belongs on the regular renderer.
        let canvas = self.x.last()?.checked_mul(*self.y.last()?)?;
        if cols.checked_mul(rows)? > (canvas / 4).min(Self::MAX_CELLS) {
            return None;
        }
        if cols == split_x.len() && rows == split_y.len() {
            return Some(false);
        }
        let cuts = |axis: &[usize], split: &[bool]| {
            let mut result = vec![0];
            for (pair, &all) in axis.windows(2).zip(split) {
                if all {
                    result.extend(pair[0] + 1..pair[1]);
                }
                result.push(pair[1]);
            }
            result
        };
        self.x = cuts(&self.x, &split_x);
        self.y = cuts(&self.y, &split_y);
        Some(true)
    }

    fn dithered(&self, img: &Image, bg: [f32; 3]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(img.data.len() * 4);
        for (j, row) in img.data.chunks_exact(img.width as usize).enumerate() {
            let y = (2 * self.y[j / 2] + j % 2) as u32;
            for (i, &pixel) in row.iter().enumerate() {
                let x = (2 * self.x[i / 2] + i % 2) as u32;
                rgba.extend(dither_over_at(pixel, bg, x, y));
            }
        }
        rgba
    }

    fn convert(cx: &Cx<'_>, comp: &Comp, (w, h): (u32, u32), old: Option<&[Card]>, now: &[Card], mode: Mode, input: Input) -> Option<(Self, Pixels)> {
        let pipe = Pipe::of(&cx.project.settings);
        let mut grid = Self::new(w, h, old.unwrap_or_default(), now);
        // A direction change across a cut can split both axes. Bound
        // the product before creating even the first compact picture.
        if (grid.x.len() - 1).checked_mul(grid.y.len() - 1)? > Self::MAX_CELLS {
            return None;
        }
        let mut img = grid.image(now, pipe);
        let small = if matches!(mode, Mode::Dithered(_) | Mode::DeepSurface(SurfaceFormat::Nv12 { dither: true })) {
            let prior = old.map(|cards| grid.image(cards, pipe));
            if grid.refine(&img, prior.as_ref(), comp.background)? {
                img = grid.image(now, pipe);
            }
            let rgba = grid.dithered(&img, comp.background);
            if let Mode::DeepSurface(format) = mode {
                // The byte packer receives the already dithered RGB samples.
                // Preserve deep provenance for hardware submission.
                let Pixels::ByteSurface(_, bytes) = Input::ByteSurface(ByteSurface::Nv12).of_rgba8(rgba, img.width, img.height) else {
                    return None;
                };
                Pixels::Surface(format, bytes)
            } else {
                input.of_rgba8(rgba, img.width, img.height)
            }
        } else {
            input.pack(cx, comp, &img, Channels::Rgb, img.width, img.height)
        };
        mode.accepts(&small, img.width, img.height).then_some((grid, small))
    }

    /// In both poses every cell of a tile has the same four phases. Check
    /// all six codes at the origin, including both rows of a mixed cell.
    fn matches_cell<T: Eq>(&self, src: &Planes<T>, old: &Planes<T>, i: usize, j: usize, cw: usize) -> bool {
        let sw = self.x.len() - 1;
        let c = j * sw + i;
        let y = 4 * j * sw + 2 * i;
        let a = self.y[j] * cw + self.x[i];
        let b = 4 * self.y[j] * cw + 2 * self.x[i];
        old.u[a] == src.u[c]
            && old.v[a] == src.v[c]
            && old.y[b..b + 2] == src.y[y..y + 2]
            && old.y[b + 2 * cw..][..2] == src.y[y + 2 * sw..][..2]
    }

    /// Expand one plane in scan order. A unit is a horizontal pair for
    /// luma and a single code for chroma. Repeat whole bands so the second
    /// luma row never takes on the first row's phase.
    fn plane<T: Copy>(&self, src: &[T], rows: usize, cw: usize, ch: usize) -> Vec<T> {
        let sw = self.x.len() - 1;
        if sw == cw && self.y.len() == 2 {
            return src.repeat(ch);
        }
        let mut dst = Vec::with_capacity(rows * cw * ch);
        self.append_plane(&mut dst, src, rows, cw);
        dst
    }

    fn append_plane<T: Copy>(&self, dst: &mut Vec<T>, src: &[T], rows: usize, cw: usize) {
        let base = dst.len();
        let sw = self.x.len() - 1;
        for (ys, band) in self.y.windows(2).zip(src.chunks_exact(rows * sw)) {
            let start = dst.len();
            if sw == cw {
                dst.extend_from_slice(band);
            } else {
                for row in band.chunks_exact(sw) {
                    for (xs, &code) in self.x.windows(2).zip(row) {
                        dst.resize(dst.len() + xs[1] - xs[0], code);
                    }
                }
            }
            let end = base + rows * cw * ys[1];
            while dst.len() < end {
                let n = (dst.len() - start).min(end - dst.len());
                dst.extend_from_within(start..start + n);
            }
        }
    }

    fn same<T: Eq>(&self, src: &Planes<T>, old: &Planes<T>, cw: usize) -> bool {
        let sw = self.x.len() - 1;
        if sw == cw && self.y.len() == 2 {
            old.y.starts_with(&src.y) && old.u.starts_with(&src.u) && old.v.starts_with(&src.v)
        } else {
            (0..self.y.len() - 1).all(|j| (0..sw).all(|i| self.matches_cell(src, old, i, j, cw)))
        }
    }

    /// The old picture is owned outright here. Recheck each representative
    /// against its own disjoint destination before writing the dirty tiles.
    fn patch<T: Copy + Eq>(&self, src: &Planes<T>, dst: &mut Planes<T>, cw: usize) -> usize {
        let sw = self.x.len() - 1;
        let mut written = 0;
        for (j, ys) in self.y.windows(2).enumerate() {
            for (i, xs) in self.x.windows(2).enumerate() {
                if self.matches_cell(src, dst, i, j, cw) {
                    continue;
                }
                let c = j * sw + i;
                let y = 4 * j * sw + 2 * i;
                written += (xs[1] - xs[0]) * (ys[1] - ys[0]);
                for cy in ys[0]..ys[1] {
                    let chroma = cy * cw + xs[0]..cy * cw + xs[1];
                    dst.u[chroma.clone()].fill(src.u[c]);
                    dst.v[chroma].fill(src.v[c]);
                    for dy in 0..2 {
                        let at = y + dy * 2 * sw;
                        let start = (2 * cy + dy) * 2 * cw;
                        let row = &mut dst.y[start + 2 * xs[0]..start + 2 * xs[1]];
                        row.as_chunks_mut::<2>().0.fill([src.y[at], src.y[at + 1]]);
                    }
                }
            }
        }
        written
    }

    fn expand<T: Copy + Eq>(&self, src: &Planes<T>, recycled: Option<Planes<T>>) -> Option<Planes<T>> {
        let (cw, ch) = (*self.x.last()?, *self.y.last()?);
        // For full-width strips use contiguous rows even if a tail is
        // available. A column walk would stride across the entire picture.
        if let Some(mut dst) = recycled
            && self.x.len() - 1 < cw
        {
            let written = self.patch(src, &mut dst, cw);
            log::trace!(target: "effectcraft_export", "tiles420 cells={} converted={} written={written} recycled=true", cw * ch, src.u.len());
            return Some(dst);
        }
        log::trace!(target: "effectcraft_export", "tiles420 cells={} converted={} written={} recycled=false", cw * ch, src.u.len(), cw * ch);
        Some(Planes {
            y: self.plane(src.y.as_chunks::<2>().0, 2, cw, ch).into_flattened(),
            u: self.plane(&src.u, 1, cw, ch),
            v: self.plane(&src.v, 1, cw, ch),
        })
    }

    /// One storage unit is a pair of Y samples or one interleaved UV
    /// pair. The compact and full surfaces have different plane offsets.
    /// Keep words opaque, including the low bits of high-aligned P010.
    fn surface<const N: usize>(
        &self,
        bytes: &[u8],
        previous: Option<Arc<Pixels>>,
        wrap: impl FnOnce(Vec<u8>) -> Pixels,
    ) -> Option<(Arc<Pixels>, bool)> {
        let (cw, ch) = (*self.x.last()?, *self.y.last()?);
        let (sw, sh) = (self.x.len() - 1, self.y.len() - 1);
        let cells = cw.checked_mul(ch)?;
        let units = cells.checked_mul(3)?;
        let (src, []) = bytes.as_chunks::<N>() else { return None };
        if src.len() != 3 * sw * sh {
            return None;
        }
        let (y, uv) = src.split_at(2 * sw * sh);
        let same = |dst: &[[u8; N]], i: usize, j: usize| {
            let origin = self.y[j] * cw + self.x[i];
            let top = 2 * self.y[j] * cw + self.x[i];
            dst[2 * cells + origin] == uv[j * sw + i]
                && dst[top] == y[2 * j * sw + i]
                && dst[top + cw] == y[(2 * j + 1) * sw + i]
        };
        if let Some(old) = &previous {
            let (Pixels::ByteSurface(_, old) | Pixels::Surface(_, old)) = old.as_ref() else { return None };
            let (dst, []) = old.as_chunks::<N>() else { return None };
            if dst.len() != units {
                return None;
            }
            if (0..sh).all(|j| (0..sw).all(|i| same(dst, i, j))) {
                return Some((previous?, true));
            }
        }

        // A weak encoder identity must expire before writing changed bytes.
        if sw < cw
            && let Some(Pixels::ByteSurface(_, mut data) | Pixels::Surface(_, mut data)) = previous.and_then(Arc::into_inner)
        {
            let dst = data.as_chunks_mut::<N>().0;
            for (j, ys) in self.y.windows(2).enumerate() {
                for (i, xs) in self.x.windows(2).enumerate() {
                    if same(dst, i, j) {
                        continue;
                    }
                    for cy in ys[0]..ys[1] {
                        let top = 2 * cy * cw;
                        let chroma = 2 * cells + cy * cw;
                        dst[top + xs[0]..top + xs[1]].fill(y[2 * j * sw + i]);
                        dst[top + cw + xs[0]..top + cw + xs[1]].fill(y[(2 * j + 1) * sw + i]);
                        dst[chroma + xs[0]..chroma + xs[1]].fill(uv[j * sw + i]);
                    }
                }
            }
            return Some((Arc::new(wrap(data)), false));
        }

        // An in-flight input stays immutable. Expand directly into one
        // allocation of the negotiated size, with no full planar copy.
        let mut dst = Vec::new();
        dst.try_reserve_exact(units).ok()?;
        self.append_plane(&mut dst, y, 2, cw);
        self.append_plane(&mut dst, uv, 1, cw);
        Some((Arc::new(wrap(dst.into_flattened())), false))
    }

    fn picture(&self, small: Pixels, previous: Option<Arc<Pixels>>) -> Option<(Arc<Pixels>, bool)> {
        match &small {
            Pixels::ByteSurface(layout, bytes) => {
                let wrap = |data| Pixels::ByteSurface(*layout, data);
                return match layout {
                    ByteSurface::Nv12 => self.surface::<2>(bytes, previous, wrap),
                    ByteSurface::P010Le => self.surface::<4>(bytes, previous, wrap),
                };
            }
            Pixels::Surface(format, bytes) => {
                let wrap = |data| Pixels::Surface(*format, data);
                return match format {
                    SurfaceFormat::Nv12 { .. } => self.surface::<2>(bytes, previous, wrap),
                    SurfaceFormat::P010Le => self.surface::<4>(bytes, previous, wrap),
                };
            }
            _ => {}
        }
        let cw = *self.x.last()?;
        if let Some(old) = &previous {
            let same = match (&small, old.as_ref()) {
                (Pixels::Yuv420(_, Frame420::Bits8(src)), Pixels::Yuv420(_, Frame420::Bits8(p))) => self.same(src, p, cw),
                (Pixels::Yuv420(_, Frame420::Bits10(src)), Pixels::Yuv420(_, Frame420::Bits10(p))) => self.same(src, p, cw),
                (Pixels::Hevc10(src), Pixels::Hevc10(p)) => self.same(src, p, cw),
                _ => return None,
            };
            if same {
                return Some((Arc::clone(old), true));
            }
        }

        // Encoders may identify an input by a Weak at either level. Move
        // uniquely owned buffers out of those identities on a change. An
        // in-flight strong owner forces a fresh expansion, never a clone.
        let recycled = previous.and_then(Arc::into_inner);
        let next = match small {
            Pixels::Yuv420(to, Frame420::Bits8(src)) => {
                let prior = match recycled {
                    Some(Pixels::Yuv420(_, Frame420::Bits8(p))) => Some(p),
                    _ => None,
                };
                Pixels::Yuv420(to, Frame420::Bits8(self.expand(&src, prior)?))
            }
            Pixels::Yuv420(to, Frame420::Bits10(src)) => {
                let prior = match recycled {
                    Some(Pixels::Yuv420(_, Frame420::Bits10(p))) => Some(p),
                    _ => None,
                };
                Pixels::Yuv420(to, Frame420::Bits10(self.expand(&src, prior)?))
            }
            Pixels::Hevc10(src) => {
                let prior = match recycled {
                    Some(Pixels::Hevc10(p)) => Arc::into_inner(p),
                    _ => None,
                };
                Pixels::Hevc10(Arc::new(self.expand(&src, prior)?))
            }
            _ => return None,
        };
        Some((Arc::new(next), false))
    }
}

impl Cx<'_> {
    /// No tail crosses independent GOP passes. The indices can be far apart
    /// or reordered. Each requested sample has its own certified geometry.
    pub(super) fn tile_gop(&self, comp: &Comp, ks: &[u64], size: (Channels, u32, u32), input: Input) -> Option<Vec<Pixels>> {
        // Independent GOP encoders share planes. Owned surfaces belong
        // to the sequential movie encoder and cannot be unwrapped here.
        if !matches!(input, Input::Yuv420(_) | Input::Main10 { .. }) {
            return None;
        }
        let (_, pictures) = self.tile_movie(comp, ks, None, size, input)?;
        // A–B–A can refer to one allocation twice. Drop all duplicate
        // owners before unwrapping any of them, then restore lane order.
        let mut owners = Vec::new();
        let mut slots = Vec::with_capacity(ks.len());
        for picture in pictures {
            let slot = owners.iter().position(|p| Arc::ptr_eq(p, &picture)).unwrap_or_else(|| {
                let i = owners.len();
                owners.push(picture);
                i
            });
            slots.push(slot);
        }
        let shared: Vec<_> = owners
            .into_iter()
            .map(|p| match Arc::try_unwrap(p).ok()? {
                Pixels::Yuv420(_, frame) => Some(Pixels::Held420(Arc::new(frame))),
                Pixels::Hevc10(p) => Some(Pixels::Hevc10(p)),
                _ => None,
            })
            .collect::<Option<_>>()?;
        slots.into_iter().map(|slot| shared[slot].share()).collect()
    }

    pub(super) fn tile_movie(
        &self,
        comp: &Comp,
        ks: &[u64],
        tail: Option<Last<Pixels>>,
        (channels, w, h): (Channels, u32, u32),
        input: Input,
    ) -> Option<(Mode, Vec<Arc<Pixels>>)> {
        let mode = Mode::new(self.project.settings.bit_depth, input)?;
        if !self.can_hold()
            || self.choice()?.renderer != crate::JobRenderer::Cpu
            || !std::ptr::eq(comp, self.comp()?)
            || (w, h) != self.aperture(comp)?.size()
            || channels != Channels::Rgb
        {
            return None;
        }
        let first = *ks.first()?;
        let tail = tail.filter(|b| b.proof == Some(Proof::Tiles(self.number, mode)) && b.frame.checked_add(1) == Some(first) && mode.accepts(&b.picture, w, h));
        // Validate every requested sample before allocating any full planes.
        // Every pose of the pass is worked out here, the one held before it too.
        let log = self.kept.get().map(|k| k.log());
        // Keep partial timings private until every conversion succeeds.
        // On a decline the ordinary draw will record its own intervals.
        let mut times = self.frame_times.as_ref().map(|_| Vec::new());
        let poses = cards(self, tail.as_ref().map(|b| b.frame), ks, log.as_ref(), times.as_mut())?;
        let mut old = if tail.is_some() { Some(poses.first()?.as_slice()) } else { None };
        let mut picture = tail.map(|b| b.picture);
        let requested = &poses[usize::from(old.is_some())..];
        // Only pin a tail across a change if a later request actually
        // needs it. Otherwise an exclusive tail remains patchable.
        let returning = old.and_then(|prior| {
            if requested.first()?.as_slice() == prior {
                return None;
            }
            let slot = requested.iter().position(|p| p.as_slice() == prior)?;
            Some((slot, Arc::clone(picture.as_ref()?)))
        });
        let mut out: Vec<Arc<Pixels>> = Vec::with_capacity(ks.len());
        let mut held = 0;
        let mut converted = 0;
        for (i, now) in requested.iter().enumerate() {
            let start = times.as_ref().map(|_| web_time::Instant::now());
            if !self.can_hold() {
                return None;
            }
            // Compare complete poses including hidden matte providers and
            // evaluated strip pixels. Bound lookback on long changing ramps.
            let recent = i.saturating_sub(16)..i.saturating_sub(1);
            if old == Some(now.as_slice()) {
                held += 1;
            } else if let Some((_, prior)) = returning.as_ref().filter(|(slot, _)| *slot == i) {
                picture = Some(Arc::clone(prior));
                held += 1;
            } else if let Some(slot) = recent.rev().find(|&slot| &requested[slot] == now) {
                picture = Some(Arc::clone(&out[slot]));
                held += 1;
            } else {
                let (grid, small) = Grid::convert(self, comp, (w, h), old, now, mode, input)?;
                converted += (grid.x.len() - 1) * (grid.y.len() - 1);
                let (next, unchanged) = grid.picture(small, picture)?;
                held += usize::from(unchanged);
                picture = Some(next);
            }
            out.push(Arc::clone(picture.as_ref()?));
            old = Some(now);
            if let (Some(rows), Some(start)) = (&mut times, start) {
                rows.get_mut(i)?.1 += start.elapsed().as_secs_f64();
            }
        }
        if !self.can_hold() || out.len() != ks.len() {
            return None;
        }
        if let (Some(log), Some(rows)) = (&self.frame_times, times) {
            log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(rows);
        }
        if let (Some(kept), Some(log)) = (self.kept.get(), log) {
            let files = log.into_files();
            for &k in ks {
                kept.note(k, files.clone());
            }
        }
        log::debug!(
            target: "effectcraft_export",
            "tiles420 first={first} frames={} held={held} cells={} converted={converted}",
            out.len(),
            u64::from(w / 2) * u64::from(h / 2) * out.len() as u64,
        );
        Some((mode, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::Held;
    use crate::{Job, JobOptions};
    use effectcraft_color::{BlendMode, Label};
    use effectcraft_project::render_queue::{ColorDepth, OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{ItemId, ItemKind, Keyframe, LayerSource, MatteKind, Project, Solid, TrackMatte, Value, build};
    use effectcraft_render::{NoFootage, passes::block_on};
    use effectcraft_time::{FrameRate, Tick};

    fn scene(depth: BitDepth) -> (Project, ItemId) {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        project.settings.bit_depth = depth;
        let mut comp = Comp::new(96, 48, rate, Tick::from_seconds_f64(1.0));
        comp.background = [0.5001; 3];
        // A one-pixel pulse in the last cell differs from the background by
        // less than an RGB byte. The other mover starts under the cover.
        for (width, height, color, positions) in [
            (1, 1, [0.5013; 3], vec![(95.5, 47.5)]),
            (24, 16, [0.1, 0.8, 0.2], vec![(24.0, 16.0)]),
            (7, 5, [0.7, 0.2, 0.1], vec![(18.5, 12.5), (23.5, 16.5), (80.5, 37.5), (80.5, 37.5), (80.5, 37.5), (18.5, 12.5)]),
            (20, 12, [0.13, 0.31, 0.87], vec![(78.0, 36.0)]),
            (10, 8, [0.2, 0.4, 0.9], vec![(-5.0, 0.0), (-5.0, 0.0), (-2.0, 1.0), (-2.0, 1.0), (95.0, 1.0), (101.0, 1.0)]),
        ] {
            let solid = Solid { width, height, color, pixel_aspect: 1.0 };
            let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
            let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (width, height), None);
            if width == 20 {
                layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(61.7);
            }
            if width == 7 {
                layer.props.prop_mut("transform/opacity").unwrap().keys = [100.0, 32.0, 47.3, 47.3, 47.3, 100.0]
                    .into_iter()
                    .enumerate()
                    .map(|(k, a)| Keyframe::new(rate.tick_of(k as i64), Value::Scalar(a)))
                    .collect();
            }
            if width == 1 {
                layer.in_point = rate.tick_of(3);
                layer.out_point = rate.tick_of(4);
            }
            layer.props.prop_mut("transform/position").unwrap().keys =
                positions.into_iter().enumerate().map(|(k, (x, y))| Keyframe::new(rate.tick_of(k as i64), Value::Vec3([x, y, 0.0]))).collect();
            comp.layers.push(layer);
        }
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        (project, id)
    }

    fn job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule) -> Job<'a> {
        Job {
            project,
            comp,
            settings,
            output,
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    #[test]
    fn odd_edges_hidden_motion_and_sub_byte_pulse_match_uncached_draws_in_both_orders() {
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        for (depth, input) in [
            (BitDepth::Bpc8, Input::Yuv420(Codes420::Eight.into())),
            (BitDepth::Bpc8, Input::Yuv420(Codes420::EightMean.into())),
            (BitDepth::Bpc8, Input::Yuv420(Codes420::Ten.into())),
            (BitDepth::Bpc16, Input::Main10 { share_with_gop: true }),
            (BitDepth::Bpc32, Input::Main10 { share_with_gop: false }),
        ] {
            let (project, id) = scene(depth);
            let job = job(&project, id, &settings, &output);
            let mut cx = Cx::new(&job);
            cx.sparse_tiles = true;
            cx.exact_holds = false;
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let held = Held::new();
            let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, size, input));
            let mut frames = batch(vec![0]);
            frames.extend(batch(vec![1, 2, 3, 4, 5]));
            assert!(Arc::ptr_eq(&frames[0], &frames[1]), "occluded motion should carry across batches");
            assert!(!Arc::ptr_eq(&frames[1], &frames[2]));
            assert_eq!(Arc::ptr_eq(&frames[2], &frames[3]), depth == BitDepth::Bpc8);
            let order = [5, 0, 3, 2, 4, 1];
            let gop = block_on(cx.gop_frames(comp, order.to_vec(), size, input, false));
            assert_eq!(gop.len(), order.len());
            assert!(match (&gop[0], &gop[1]) {
                (Pixels::Held420(a), Pixels::Held420(b)) => Arc::ptr_eq(a, b),
                (Pixels::Hevc10(a), Pixels::Hevc10(b)) => Arc::ptr_eq(a, b),
                _ => false,
            });
            let mut full = cx.renderer();
            full.cache = None;
            for (k, got) in (0..6).zip(frames.iter().map(Arc::as_ref)).chain(order.into_iter().zip(&gop)) {
                let img = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                let expected = input.pack(&cx, comp, &img, Channels::Rgb, comp.width, comp.height);
                match (&expected, got) {
                    (Pixels::Hevc10(a), Pixels::Hevc10(b)) => assert_eq!(a, b, "frame {k}"),
                    (Pixels::Yuv420(_, a), Pixels::Yuv420(_, b)) => assert_eq!(a, b, "frame {k}"),
                    (Pixels::Yuv420(_, a), Pixels::Held420(b)) => assert_eq!(a, b.as_ref(), "frame {k}"),
                    _ => panic!("unexpected packing for frame {k}"),
                }
            }
        }
    }

    /// As the app exports: a GPU, layer caches and a disk cache are attached.
    #[test]
    fn returning_poses_keep_nonadjacent_movie_and_gop_slots_without_losing_a_pulse() {
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        for (depth, input) in [
            (BitDepth::Bpc8, Input::Yuv420(Codes420::EightMean.into())),
            (BitDepth::Bpc32, Input::Main10 { share_with_gop: true }),
            (BitDepth::Bpc16, Input::Main10 { share_with_gop: false }),
        ] {
            let (project, id) = scene(depth);
            let job = job(&project, id, &settings, &output);
            let mut cx = Cx::new(&job);
            cx.sparse_tiles = true;
            cx.exact_holds = false;
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let held = Held::new();
            let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, size, input));
            // At 0 and 5 the mover is hidden by the same card. At 2 it
            // is exposed. The last-cell pulse at 3 survives only at depth.
            let order = [5, 2, 3, 0, 2];
            let frames = batch(order.to_vec());
            assert!(Arc::ptr_eq(&frames[0], &frames[3]));
            assert!(Arc::ptr_eq(&frames[1], &frames[4]));
            assert!(!Arc::ptr_eq(&frames[0], &frames[1]));
            assert_eq!(Arc::ptr_eq(&frames[1], &frames[2]), depth == BitDepth::Bpc8);
            let continued = batch(vec![3, 2]);
            assert!(Arc::ptr_eq(&frames[4], &continued[1]));

            let pass = block_on(cx.gop_frames(comp, order.to_vec(), size, input, false));
            let shared = |i: usize, j: usize| match (&pass[i], &pass[j]) {
                (Pixels::Held420(a), Pixels::Held420(b)) => Arc::ptr_eq(a, b),
                (Pixels::Hevc10(a), Pixels::Hevc10(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            assert!(shared(0, 3) && shared(1, 4));
            let bits = if depth == BitDepth::Bpc8 { 8 } else { 10 };
            let mut full = cx.renderer();
            full.cache = None;
            for (i, k) in order.into_iter().enumerate() {
                let image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                let reference = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
                match (frames[i].as_ref(), &pass[i], &reference) {
                    (Pixels::Hevc10(a), Pixels::Hevc10(b), Pixels::Hevc10(c)) => {
                        assert_eq!(a, c);
                        assert_eq!(b, c);
                    }
                    (a, b, c) => {
                        let expected = c.planes(bits, comp.width, comp.height).unwrap();
                        assert_eq!(*a.planes(bits, comp.width, comp.height).unwrap(), *expected);
                        assert_eq!(*b.planes(bits, comp.width, comp.height).unwrap(), *expected);
                    }
                }
            }
        }
    }

    #[test]
    fn native_dispatch_keeps_an_independent_soundtrack_out_of_the_picture() {
        use effectcraft_project::{Footage, FootageKind};

        let (mut project, id) = scene(BitDepth::Bpc8);
        let comp = project.comp(id).unwrap().clone();
        let track = Footage { kind: FootageKind::Audio, duration: comp.duration, has_audio: true, has_video: false, ..Default::default() };
        let item = project.add_item("Audio", Label::Red, None, ItemKind::Footage(track));
        let layer = build::layer(&mut project, &comp, "Audio", LayerSource::Footage { item }, (0, 0), None);
        let provider = layer.id;
        project.comp_mut(id).unwrap().layers.push(layer);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let input = Input::Yuv420(Codes420::Eight.into());
        {
            // Exercise the queue default without forcing the switch in Cx.
            let job = job(&project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let held = Held::new();
            let size = (Channels::Rgb, comp.width, comp.height);
            let frames = block_on(cx.movie_frames(comp, vec![0, 1, 2], &held, size, input));
            let tiled = held.last.lock().unwrap().as_ref().is_some_and(|p| matches!(p.proof, Some(Proof::Tiles(..))));
            assert_eq!(tiled, crate::switch::Exact::Tiles.allowed());
            let mut full = cx.renderer();
            full.cache = None;
            for (k, actual) in frames.iter().enumerate() {
                let img = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                let expected = input.pack(&cx, comp, &img, Channels::Rgb, comp.width, comp.height);
                assert_eq!(*actual.planes(8, comp.width, comp.height).unwrap(), *expected.planes(8, comp.width, comp.height).unwrap());
            }
        }
        let eligible = |project: &Project| {
            let job = job(project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let accepted = cx.tile_movie(comp, &[0], None, (Channels::Rgb, comp.width, comp.height), input).is_some();
            assert_eq!(accepted, crate::cert::tile_candidate(&job));
            accepted
        };
        assert!(eligible(&project));
        project.comp_mut(id).unwrap().layers[0].track_matte = Some(TrackMatte { layer: provider, kind: MatteKind::Alpha });
        assert!(!eligible(&project));
        project.comp_mut(id).unwrap().layers[0].track_matte = None;
        let ItemKind::Footage(f) = &mut project.item_mut(item).unwrap().kind else { panic!() };
        f.has_video = true;
        assert!(!eligible(&project));
    }

    struct Attached;

    impl crate::HardwareVideo for Attached {
        fn open<'a>(
            &'a self,
            _: &crate::HardwareRequest,
            _: Option<&'a std::sync::atomic::AtomicBool>,
        ) -> Result<Box<dyn crate::HardwareJob + 'a>, crate::HardwareRefusal> {
            panic!("rendering a negotiated input must not reopen the encoder")
        }
    }

    #[test]
    fn generated_movie_needs_no_strict_reads_or_detached_encoder() {
        let (mut project, id) = scene(BitDepth::Bpc8);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let input = Input::Yuv420(Codes420::Eight.into());
        for hardware in [None, Some(&Attached as &dyn crate::HardwareVideo)] {
            let mut job = job(&project, id, &settings, &output);
            job.options.strict_footage = false;
            job.options.hardware = hardware;
            let mut cx = Cx::new(&job);
            cx.sparse_tiles = true;
            let comp = cx.comp().unwrap();
            let held = Held::new();
            let size = (Channels::Rgb, comp.width, comp.height);
            let frames = block_on(cx.movie_frames(comp, vec![0, 1], &held, size, input));
            assert!(Arc::ptr_eq(&frames[0], &frames[1]));
            assert!(matches!(held.last.lock().unwrap().as_ref().unwrap().proof, Some(Proof::Tiles(..))));
        }

        // Even a currently trimmed source invalidates the whole certificate.
        project.comp_mut(id).unwrap().layers[0].source = LayerSource::Footage { item: id };
        let mut job = job(&project, id, &settings, &output);
        job.options.strict_footage = false;
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        assert!(cx.tile_movie(comp, &[0], None, (Channels::Rgb, comp.width, comp.height), input).is_none());
    }

    fn surface_bytes(picture: &Pixels) -> &[u8] {
        match picture {
            Pixels::ByteSurface(_, bytes) | Pixels::Surface(_, bytes) => bytes,
            _ => panic!("expected an owned encoder surface"),
        }
    }

    #[test]
    fn hardware_movie_recycles_only_exclusive_surfaces_and_preserves_deep_pulses() {
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let nv12 = Input::ByteSurface(ByteSurface::Nv12);
        let p010 = Input::ByteSurface(ByteSurface::P010Le);
        let deep = Input::Surface { format: SurfaceFormat::P010Le, lease: false };
        let lease = Input::Surface { format: SurfaceFormat::Nv12 { dither: false }, lease: true };
        for (depth, input, reference) in [
            (BitDepth::Bpc8, nv12, nv12),
            (BitDepth::Bpc8, lease, nv12),
            (BitDepth::Bpc8, p010, p010),
            (BitDepth::Bpc16, deep, deep),
            (BitDepth::Bpc32, deep, deep),
        ] {
            let (project, id) = scene(depth);
            let settings = RenderSettings::default();
            let mut job = job(&project, id, &settings, &output);
            job.options.hardware = Some(&Attached);
            job.options.strict_footage = false;
            let mut cx = Cx::new(&job);
            cx.sparse_tiles = true;
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let held = Held::new();
            let render = |k| block_on(cx.movie_frames(comp, vec![k], &held, size, input)).pop().unwrap();
            let mut full = cx.renderer();
            full.cache = None;
            let compare = |k, actual: &Pixels| {
                let image = full.comp_frame(id, comp.frame_rate.tick_of(k));
                let expected = reference.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
                match (actual, &expected) {
                    (Pixels::ByteSurface(a, _), Pixels::ByteSurface(b, _)) => assert_eq!(a, b),
                    (Pixels::Surface(a, _), Pixels::Surface(b, _)) => assert_eq!(a, b),
                    _ => panic!("changed surface provenance"),
                }
                assert_eq!(surface_bytes(actual), surface_bytes(&expected), "{depth:?} frame {k}");
            };
            let first = render(1);
            compare(1, &first);
            let storage = surface_bytes(&first).as_ptr();
            let prior = Arc::downgrade(&first);
            drop(first);
            let changed = render(2);
            assert!(prior.upgrade().is_none());
            assert_eq!(surface_bytes(&changed).as_ptr(), storage);
            let pulse = render(3);
            assert_eq!(Arc::ptr_eq(&changed, &pulse), depth == BitDepth::Bpc8);
            compare(2, &changed);
            compare(3, &pulse);
            assert!(matches!(held.last.lock().unwrap().as_ref().unwrap().proof, Some(Proof::Tiles(..))));
        }
    }

    #[test]
    fn a_moving_matte_cannot_share_a_tail_across_surface_layouts() {
        let (project, id) = matte_scene(MatteKind::AlphaInverted, false, true);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.sparse_tiles = true;
        let comp = cx.comp().unwrap();
        let held = Held::new();
        let size = (Channels::Rgb, comp.width, comp.height);
        let mut full = cx.renderer();
        full.cache = None;
        // The matte leaves at frame two. Identical poses on frames two
        // and three still require different byte layouts.
        for (k, layout) in [ByteSurface::Nv12, ByteSurface::Nv12, ByteSurface::Nv12, ByteSurface::P010Le].into_iter().enumerate() {
            let input = Input::ByteSurface(layout);
            let frames = block_on(cx.movie_frames(comp, vec![k as u64], &held, size, input));
            let image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
            let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
            assert_eq!(surface_bytes(&frames[0]), surface_bytes(&expected));
            assert!(matches!(held.last.lock().unwrap().as_ref().unwrap().proof, Some(Proof::Tiles(..))));
        }
    }

    #[test]
    fn detailed_log_includes_holds_once_and_discards_a_failed_conversion() {
        let (project, id) = scene(BitDepth::Bpc32);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let mut job = job(&project, id, &settings, &output);
        job.options.log = effectcraft_project::render_queue::RenderLog::PlusPerFrameInfo;
        let mut cx = Cx::new(&job);
        cx.sparse_tiles = true;
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let log = cx.frame_times.as_ref().unwrap();
        // Dense dither fails after the poses have all been evaluated.
        let dither = Input::Surface { format: SurfaceFormat::Nv12 { dither: true }, lease: false };
        assert!(cx.tile_movie(comp, &[0, 1], None, size, dither).is_none());
        assert!(log.lock().unwrap().is_empty());

        let input = Input::Surface { format: SurfaceFormat::P010Le, lease: false };
        let held = Held::new();
        let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, size, input));
        let first = batch(vec![0]);
        let later = batch(vec![1, 3, 2]);
        assert!(Arc::ptr_eq(&first[0], &later[0]));
        assert!(matches!(held.last.lock().unwrap().as_ref().unwrap().proof, Some(Proof::Tiles(..))));
        let indices: Vec<_> = log.lock().unwrap().iter().map(|&(index, _)| index).collect();
        assert_eq!(indices, [0, 1, 3, 2]);
    }

    #[test]
    fn tiles_reach_a_queue_job_and_record_what_each_frame_was_drawn_from() {
        let (mut project, id) = scene(BitDepth::Bpc8);
        project.settings.gpu_acceleration = false;
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let layers = effectcraft_render::LayerCache::new(1 << 20);
        let dir = tempfile::tempdir().unwrap();
        let disk = effectcraft_render::disk_cache::DiskCache::open(dir.path(), 1 << 20).unwrap();
        let accel = crate::pipeline::tests::NoAccel;
        let job = Job {
            accel: Some(&accel),
            options: JobOptions {
                strict_footage: true,
                caches: Some(crate::JobCaches { cpu: &layers, gpu: &layers }),
                kept: Some(disk.as_ref()),
                ..Default::default()
            },
            ..job(&project, id, &settings, &output)
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let input = Input::Yuv420(Codes420::Eight.into());
        let order = [5, 0, 3, 2, 4, 1];
        let (_, pictures) = cx.tile_movie(comp, &order, None, (Channels::Rgb, comp.width, comp.height), input).unwrap();
        let mut full = cx.renderer();
        full.cache = None;
        for (k, actual) in order.into_iter().zip(pictures) {
            let image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
            let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
            let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (actual.as_ref(), expected) else { panic!() };
            assert_eq!(*got, want, "frame {k}");
            assert!(cx.kept.get().unwrap().files(k).is_some(), "frame {k} has no record of its files");
        }
    }

    #[test]
    fn changing_only_an_interior_effect_matches_uncached_planes_at_each_render_depth() {
        let (mut project, id) = scene(BitDepth::Bpc8);
        let rate = FrameRate::FPS_25;
        let ids = &mut build::Ids(&mut project.next_id);
        let effect = |name| effectcraft_effects::find(name).unwrap();
        let mut tint = effectcraft_effects::instantiate(effect("ec.color.tint"), ids, "Tint", [20.0, 12.0]);
        tint.get_mut("white").unwrap().value = Value::Color([0.9123, 0.2537, 0.4721, 1.0]);
        tint.get_mut("amount").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(3.7)), Keyframe::new(rate.tick_of(2), Value::Scalar(97.8))];
        let mut tri = effectcraft_effects::instantiate(effect("ec.color.tritone"), ids, "Tritone", [20.0, 12.0]);
        tri.get_mut("blend").unwrap().value = Value::Scalar(42.25);
        let layers = &mut project.comp_mut(id).unwrap().layers;
        let mut card = layers.remove(3);
        layers.clear();
        let stack = card.props.sub_mut("effects").unwrap();
        stack.children.push(tint.into());
        stack.children.push(tri.into());
        layers.push(card);
        let output = OutputModule::for_format(OutputFormat::Hevc);
        for (color_depth, input) in [
            (ColorDepth::Bpc8, Input::Yuv420(Codes420::Eight.into())),
            (ColorDepth::Bpc8, Input::Yuv420(Codes420::Ten.into())),
            (ColorDepth::Bpc16, Input::Main10 { share_with_gop: false }),
            (ColorDepth::Bpc32, Input::Main10 { share_with_gop: false }),
        ] {
            let settings = RenderSettings { color_depth, ..Default::default() };
            let job = job(&project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let order = [3, 2, 0, 1, 2];
            let (_, pictures) = cx.tile_movie(comp, &order, None, (Channels::Rgb, comp.width, comp.height), input).unwrap();
            assert!(Arc::ptr_eq(&pictures[0], &pictures[1]));
            assert!(!Arc::ptr_eq(&pictures[1], &pictures[2]));
            let mut full = cx.renderer();
            full.cache = None;
            for (k, actual) in order.into_iter().zip(pictures) {
                let image = full.comp_frame(id, rate.tick_of(k as i64));
                let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
                let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (actual.as_ref(), expected) else { panic!() };
                assert_eq!(*got, want, "depth {color_depth:?}, frame {k}");
            }
        }
    }

    #[test]
    fn queue_services_allow_a_uniform_4k_grade_but_an_expression_vetoes_it() {
        struct Unused;
        impl effectcraft_render::ExprHost for Unused {
            fn eval(
                &self,
                _: &effectcraft_render::EvalCtx,
                _: &effectcraft_project::Layer,
                _: &effectcraft_project::Property,
                _: &Value,
            ) -> Result<Value, String> {
                panic!("tile proof must not execute expressions");
            }
        }

        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc32;
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(3840, 2160, rate, rate.tick_of(8));
        let solid = Solid { width: comp.width, height: comp.height, color: [0.734, 0.205, 0.461], pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (comp.width, comp.height), None);
        let tint = effectcraft_effects::instantiate(
            effectcraft_effects::find("ec.color.tint").unwrap(),
            &mut build::Ids(&mut project.next_id),
            "Tint",
            [3840.0, 2160.0],
        );
        card.props.sub_mut("effects").unwrap().children.push(tint.into());
        comp.layers.push(card);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let cache = effectcraft_render::LayerCache::new(1024);
        let proof = |project: &Project| {
            let mut job = job(project, id, &settings, &output);
            job.options.caches = Some(crate::JobCaches { cpu: &cache, gpu: &cache });
            job.expr = Some(&Unused);
            cards(&Cx::new(&job), None, &[0], None, None)
        };
        let poses = proof(&project).unwrap();
        let image = Grid::new(3840, 2160, &[], &poses[0]).image(&poses[0], Pipe::of(&project.settings));
        assert!(image.data.len() < 3840 * 2160 / 10);
        assert!(image.data.iter().all(|p| p[3] > 0.0));
        project.comp_mut(id).unwrap().layers[0].props.prop_mut("effects/#1/amount").unwrap().expr =
            Some(effectcraft_project::Expression { text: "time".into(), enabled: true });
        assert!(proof(&project).is_none());
    }

    #[test]
    fn a_spatial_node_vetoes_even_an_inactive_layer_before_any_tile_is_published() {
        let (mut project, id) = scene(BitDepth::Bpc32);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let admits = |project: &Project| {
            let job = job(project, id, &settings, &output);
            cards(&Cx::new(&job), None, &[0, 1], None, None).is_some()
        };
        assert!(admits(&project));
        let blur =
            effectcraft_effects::instantiate(effectcraft_effects::find("ec.blur.gaussian").unwrap(), &mut build::Ids(&mut project.next_id), "Blur", [1.0; 2]);
        project.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(blur.into());
        assert!(!admits(&project));
    }

    #[test]
    fn identical_geometry_cannot_carry_a_different_packer_or_job() {
        let (project, id) = scene(BitDepth::Bpc8);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.sparse_tiles = true;
        let held = Held::new();
        let render = |cx: &Cx<'_>, k, codes| {
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            block_on(cx.movie_frames(comp, vec![k], &held, size, Input::Yuv420(Yuv420::from(codes))))
        };
        let bytes = render(&cx, 5, Codes420::Eight);
        let words = render(&cx, 6, Codes420::Ten);
        assert!(!Arc::ptr_eq(&bytes[0], &words[0]));
        assert!(matches!(words[0].as_ref(), Pixels::Yuv420(_, Frame420::Bits10(_))));
        let mut other = Cx::new(&job);
        other.sparse_tiles = true;
        let fresh = render(&other, 7, Codes420::Ten);
        assert!(!Arc::ptr_eq(&words[0], &fresh[0]));
    }

    #[test]
    fn consumed_tail_recycles_planes_but_never_changes_an_encoders_picture() {
        let (project, id) = scene(BitDepth::Bpc32);
        let settings = RenderSettings { color_depth: ColorDepth::Bpc32, ..Default::default() };
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.sparse_tiles = true;
        cx.exact_holds = false;
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Main10 { share_with_gop: true };
        let held = Held::new();
        let render = |k| block_on(cx.movie_frames(comp, vec![k], &held, size, input)).pop().unwrap();
        let mut full = cx.renderer();
        full.cache = None;
        let expected = |k| {
            let image = full.comp_frame(id, comp.frame_rate.tick_of(k));
            let Pixels::Hevc10(p) = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height) else { panic!() };
            p
        };

        let first = render(1);
        let Pixels::Hevc10(planes) = first.as_ref() else { panic!() };
        let buffers = |p: &Planes<u16>| (p.y.as_ptr(), p.u.as_ptr(), p.v.as_ptr());
        let storage = buffers(planes);
        let outer = Arc::downgrade(&first);
        let inner = Arc::downgrade(planes);
        drop(first);

        // With only weak observers the previous vectors can move, but
        // neither identity may now point at the moving card's new pose.
        let second = render(2);
        let Pixels::Hevc10(planes) = second.as_ref() else { panic!() };
        assert_eq!(buffers(planes), storage);
        assert!(outer.upgrade().is_none() && inner.upgrade().is_none());
        assert_eq!(planes, &expected(2));

        // An encoder can retain the inner picture alone. A one-pixel
        // change in the last cell must survive without changing that input.
        let submitted = Arc::clone(planes);
        drop(second);
        let third = render(3);
        let Pixels::Hevc10(planes) = third.as_ref() else { panic!() };
        assert_ne!(buffers(planes), storage);
        assert_ne!(planes, &submitted);
        assert_eq!(planes, &expected(3));
        assert_eq!(submitted, expected(2));
    }

    #[test]
    fn unequal_bands_repeat_complete_row_pairs_and_replace_every_phase() {
        let grid = Grid { x: vec![0, 1, 5, 7], y: vec![0, 3, 4, 9] };
        let mut src = Planes { y: (400u16..436).collect(), u: (500..509).collect(), v: (600..609).collect() };
        let old = grid.expand(&src, None).unwrap();
        // Last mixed cell, bottom right only. A top-row probe would hold.
        *src.y.last_mut().unwrap() += 1;
        assert!(!grid.same(&src, &old, 7));
        let mut out = old.clone();
        let written = grid.patch(&src, &mut out, 7);
        assert!(written > 0 && written < old.u.len());
        assert_ne!(out, old);
        let mut expected = Planes { y: Vec::new(), u: Vec::new(), v: Vec::new() };
        for j in [0, 0, 0, 1, 2, 2, 2, 2, 2] {
            for dy in 0..2 {
                for i in [0, 1, 1, 1, 1, 2, 2] {
                    let y = (2 * j + dy) * 6 + 2 * i;
                    expected.y.extend_from_slice(&src.y[y..y + 2]);
                    if dy == 0 {
                        expected.u.push(src.u[3 * j + i]);
                        expected.v.push(src.v[3 * j + i]);
                    }
                }
            }
        }
        assert_eq!(out, expected);
        assert_eq!(grid.expand(&src, None).unwrap(), expected);
        assert!(grid.same(&src, &expected, 7));
    }

    #[test]
    fn matching_luma_cannot_hide_a_chroma_change() {
        let grid = Grid::new(12, 6, &[], &[]);
        let mut cell = Planes { y: vec![501u16; 4], u: vec![512], v: vec![512] };
        let old = grid.expand(&cell, None).unwrap();
        for u in [true, false] {
            let code = if u { &mut cell.u[0] } else { &mut cell.v[0] };
            *code += 1;
            assert!(!grid.same(&cell, &old, 6));
            let patched = grid.expand(&cell, Some(old.clone())).unwrap();
            assert_ne!(patched, old);
            assert_eq!(patched, grid.expand(&cell, None).unwrap());
            cell.u[0] = 512;
            cell.v[0] = 512;
        }
    }

    fn shallow_ramp() -> (Project, ItemId) {
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(256, 144, rate, rate.tick_of(4));
        comp.background = [0.0; 3];
        let solid = Solid { width: 63, height: 31, color: [0.0; 3], pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Ramp", LayerSource::Solid { item }, (63, 31), None);
        layer.out_point = rate.tick_of(2);
        layer.props.prop_mut("transform/position").unwrap().keys = vec![
            Keyframe::new(Tick::ZERO, Value::Vec3([48.5, 36.5, 0.0])),
            Keyframe::new(rate.tick_of(1), Value::Vec3([142.5, 36.5, 0.0])),
        ];
        let spec = effectcraft_effects::find("ec.generate.gradientramp").unwrap();
        let mut ramp = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), "Ramp", [63.0, 31.0]);
        ramp.get_mut("start").unwrap().value = Value::Vec2([0.0; 2]);
        ramp.get_mut("end").unwrap().keys = vec![
            Keyframe::new(Tick::ZERO, Value::Vec2([63.0, 0.0])),
            Keyframe::new(rate.tick_of(1), Value::Vec2([0.0, 31.0])),
        ];
        // Both end colours round to the same undithered RGB byte.
        for (name, gray) in [("startColor", 0.5001), ("endColor", 0.5013)] {
            ramp.get_mut(name).unwrap().value = Value::Color([gray, gray, gray, 1.0]);
        }
        layer.props.sub_mut("effects").unwrap().children.push(ramp.into());
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        (project, id)
    }

    #[test]
    fn odd_crop_rebases_both_ramp_axes_and_erases_the_previous_pose_after_a_cut() {
        use effectcraft_project::render_queue::Crop;

        let (project, id) = shallow_ramp();
        let settings = RenderSettings { color_depth: ColorDepth::Bpc32, ..Default::default() };
        // 177 × 113 is fitted to 176 × 112. Both ramps lose leading
        // samples, and their phases differ from those on the full canvas.
        let crop = Crop { enabled: true, left: 31, top: 27, right: 48, bottom: 4, ..Default::default() };
        let output = OutputModule { crop, ..OutputModule::for_format(OutputFormat::Hevc) };
        let job = job(&project, id, &settings, &output);
        let mut cx = Cx::new(&job);
        cx.clip_crop = true;
        cx.sparse_tiles = true;
        let comp = cx.comp().unwrap();
        let (w, h) = output.output_size(comp, &settings);
        let size = (Channels::Rgb, w, h);
        let mut full = cx.renderer();
        full.cache = None;
        for input in [Input::Main10 { share_with_gop: false }, Input::Yuv420(Codes420::Eight.into())] {
            let held = Held::new();
            let mut frames = block_on(cx.movie_frames(comp, vec![0], &held, size, input));
            frames.extend(block_on(cx.movie_frames(comp, vec![1, 2, 3], &held, size, input)));
            assert!(matches!(held.last.lock().unwrap().as_ref().unwrap().proof, Some(Proof::Tiles(..))));
            assert!(Arc::ptr_eq(&frames[2], &frames[3]));
            for (k, actual) in frames.iter().enumerate() {
                let full_image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                let image = full_image.crop(31, 27, 177, 113);
                let expected = input.pack(&cx, comp, &image, Channels::Rgb, w, h);
                let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (actual.as_ref(), expected) else { panic!("expected planes") };
                assert_eq!(*got, want, "frame {k}");
            }
        }
        let input = Input::Yuv420(Codes420::Eight.into());
        assert!(cx.tile_movie(comp, &[0], None, (Channels::Rgb, comp.width, comp.height), input).is_none());
    }

    #[test]
    fn sub_byte_ramps_keep_native_luma_and_dither_phase_through_axis_changes_and_cuts() {
        let (project, id) = shallow_ramp();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let order = [0, 1, 2, 0, 2, 1];
        for color_depth in [ColorDepth::Bpc16, ColorDepth::Bpc32] {
            let settings = RenderSettings { color_depth, ..Default::default() };
            let job = job(&project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let mut full = cx.renderer();
            full.cache = None;
            for input in [Input::Main10 { share_with_gop: false }, Input::Yuv420(Codes420::Eight.into()), Input::Yuv420(Codes420::Ten.into())] {
                let (_, pictures) = cx.tile_movie(comp, &order, None, (Channels::Rgb, comp.width, comp.height), input).unwrap();
                if matches!(input, Input::Main10 { .. }) {
                    let Pixels::Yuv420(_, Frame420::Bits10(planes)) = pictures[0].as_ref() else { panic!() };
                    let start = 21 * comp.width as usize + 17;
                    assert!(planes.y[start] < planes.y[start + 62], "a byte test would flatten the ramp");
                }
                for (k, actual) in order.into_iter().zip(pictures) {
                    let img = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                    let expected = input.pack(&cx, comp, &img, Channels::Rgb, comp.width, comp.height);
                    let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (actual.as_ref(), expected) else { panic!() };
                    assert_eq!(*got, want, "depth {color_depth:?}, frame {k}");
                }
            }
        }
    }

    #[test]
    fn a_full_width_ramp_repeats_native_rows_but_never_repeats_dense_dither() {
        let (mut project, id) = shallow_ramp();
        let comp = project.comp_mut(id).unwrap();
        (comp.width, comp.height) = (64, 32);
        let layer = &mut comp.layers[0];
        let position = layer.props.prop_mut("transform/position").unwrap();
        position.keys.clear();
        position.value = Value::Vec3([31.5, 15.5, 0.0]);
        let LayerSource::Solid { item } = layer.source else { panic!() };
        let ItemKind::Solid(solid) = &mut project.item_mut(item).unwrap().kind else { panic!() };
        (solid.width, solid.height) = (64, 32);
        let settings = RenderSettings { color_depth: ColorDepth::Bpc32, ..Default::default() };
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = job(&project, id, &settings, &output);
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let order = [0, 2, 0];
        assert!(cx.tile_movie(comp, &order, None, size, Input::Yuv420(Codes420::Eight.into())).is_none());
        let input = Input::Main10 { share_with_gop: true };
        let (_, pictures) = cx.tile_movie(comp, &order, None, size, input).unwrap();
        let mut full = cx.renderer();
        full.cache = None;
        for (k, actual) in order.into_iter().zip(pictures) {
            let image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
            let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
            let (Pixels::Hevc10(got), Pixels::Hevc10(want)) = (actual.as_ref(), expected) else { panic!() };
            assert_eq!(got, &want, "frame {k}");
        }
    }

    #[test]
    fn a_single_oblique_sample_radial_shape_or_scatter_vetoes_strip_reuse() {
        let (project, id) = shallow_ramp();
        let settings = RenderSettings { color_depth: ColorDepth::Bpc32, ..Default::default() };
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let admits = |project: &Project| {
            let job = job(project, id, &settings, &output);
            cards(&Cx::new(&job), None, &[0, 1], None, None).is_some()
        };
        assert!(admits(&project));
        for (name, value) in [("end", Value::Vec2([0.0001, 31.0])), ("shape", Value::Enum(1)), ("scatter", Value::Scalar(0.01))] {
            let mut edited = project.clone();
            let props = &mut edited.comp_mut(id).unwrap().layers[0].props;
            let prop = props.prop_mut(&format!("effects/#1/{name}")).unwrap();
            if name == "end" {
                prop.keys[1].value = value;
            } else {
                prop.value = value;
            }
            assert!(!admits(&edited), "{name} varies in both dimensions");
        }
    }

    fn matte_scene(kind: MatteKind, visible: bool, preserve: bool) -> (Project, ItemId) {
        let (mut project, id) = scene(BitDepth::Bpc8);
        let comp = project.comp_mut(id).unwrap();
        comp.background = [0.0; 3];
        comp.layers.truncate(4);
        comp.layers.remove(0);
        // The 7×5 input moves and fades behind the 24×16 fill, then
        // disappears. The backdrop has partial alpha and a smaller extent.
        let matte = comp.layers[1].id;
        comp.layers[1].switches.video = visible;
        comp.layers[1].out_point = comp.frame_rate.tick_of(2);
        comp.layers[0].track_matte = Some(TrackMatte { layer: matte, kind });
        comp.layers[0].preserve_transparency = preserve;
        comp.layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.1);
        comp.layers[2].props.prop_mut("transform/position").unwrap().keys[0].value = Value::Vec3([24.0, 16.0, 0.0]);
        (project, id)
    }

    #[test]
    fn moving_matte_and_backdrop_coverage_match_uncached_planes_through_a_cut() {
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let order = [0, 2, 1, 0];
        for kind in MatteKind::ALL {
            for (visible, preserve, color_depth, input) in [
                (false, false, ColorDepth::Bpc8, Input::Yuv420(Codes420::Eight.into())),
                (true, true, ColorDepth::Bpc16, Input::Yuv420(Codes420::EightMean.into())),
                (false, true, ColorDepth::Bpc32, Input::Main10 { share_with_gop: true }),
            ] {
                let (project, id) = matte_scene(kind, visible, preserve);
                let settings = RenderSettings { color_depth, ..Default::default() };
                let job = job(&project, id, &settings, &output);
                let cx = Cx::new(&job);
                let comp = cx.comp().unwrap();
                let size = (Channels::Rgb, comp.width, comp.height);
                let (_, pictures) = cx.tile_movie(comp, &order, None, size, input).unwrap();
                assert!(!Arc::ptr_eq(&pictures[0], &pictures[1]), "{kind:?} must change at the cut");
                let mut full = cx.renderer();
                full.cache = None;
                for (k, actual) in order.into_iter().zip(pictures) {
                    let image = full.comp_frame(id, comp.frame_rate.tick_of(k as i64));
                    let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
                    match (actual.as_ref(), expected) {
                        (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) => assert_eq!(got, &want, "{kind:?}, {color_depth:?}, frame {k}"),
                        (Pixels::Hevc10(got), Pixels::Hevc10(want)) => assert_eq!(got, &want, "{kind:?}, frame {k}"),
                        _ => panic!("unexpected packing"),
                    }
                }
            }
        }
    }

    #[test]
    fn screen_keeps_the_backdrop_under_an_opaque_matte_and_under_preserved_alpha() {
        let settings = RenderSettings { color_depth: ColorDepth::Bpc32, ..Default::default() };
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let input = Input::Main10 { share_with_gop: false };
        for preserve in [false, true] {
            let (mut project, id) = matte_scene(MatteKind::Alpha, false, preserve);
            let comp = project.comp_mut(id).unwrap();
            comp.layers[0].blend_mode = BlendMode::Screen;
            comp.layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(100.0);
            if preserve {
                comp.layers[0].track_matte = None;
                comp.layers.remove(1);
            }
            let job = job(&project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let (_, pictures) = cx.tile_movie(comp, &[0], None, size, input).unwrap();
            let mut full = cx.renderer();
            full.cache = None;
            let image = full.comp_frame(id, Tick::ZERO);
            let expected = input.pack(&cx, comp, &image, Channels::Rgb, comp.width, comp.height);
            let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (pictures[0].as_ref(), expected) else { panic!() };
            assert_eq!(got, &want, "preserve {preserve}");
        }
    }

    #[test]
    fn a_hidden_matte_must_be_certified_even_when_outside_its_trim() {
        let (mut project, id) = matte_scene(MatteKind::AlphaInverted, false, false);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let admits = |project: &Project| {
            let job = job(project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            cx.tile_movie(comp, &[2], None, size, Input::Yuv420(Codes420::Eight.into())).is_some()
        };
        assert!(admits(&project));
        project.comp_mut(id).unwrap().layers[0].blend_mode = BlendMode::Dissolve;
        assert!(!admits(&project));
        project.comp_mut(id).unwrap().layers[0].blend_mode = BlendMode::Normal;
        let fill = project.comp(id).unwrap().layers[0].id;
        let background = project.comp(id).unwrap().layers[2].id;
        for layer in [background, fill] {
            project.comp_mut(id).unwrap().layers[1].track_matte = Some(TrackMatte { layer, kind: MatteKind::Alpha });
            assert!(!admits(&project));
        }
        let comp = project.comp_mut(id).unwrap();
        comp.layers.remove(1);
        assert!(!admits(&project));
    }

    #[test]
    fn sparse_dither_preserves_canvas_coordinates_and_erases_old_noise_on_a_cut() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(96, 48, rate, rate.tick_of(4));
        comp.background = [0.0; 3];
        // At (26, 10) the first cell rounds entirely to black, while
        // later cells of the same card have lit pixels. Comparing only
        // that first cell on the cut to black would leave a ghost.
        let solid = Solid { width: 12, height: 8, color: [0.25 / 255.0; 3], pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (12, 8), None);
        card.out_point = rate.tick_of(2);
        card.props.prop_mut("transform/position").unwrap().keys = vec![
            Keyframe::new(Tick::ZERO, Value::Vec3([32.0, 14.0, 0.0])),
            Keyframe::new(rate.tick_of(1), Value::Vec3([63.0, 25.0, 0.0])),
        ];
        comp.layers.push(card);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let order = [0, 2, 1, 1, 0];
        for color_depth in [ColorDepth::Bpc16, ColorDepth::Bpc32] {
            let settings = RenderSettings { color_depth, ..Default::default() };
            let job = job(&project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let mut full = cx.renderer();
            full.cache = None;
            let surface = Input::Surface { format: SurfaceFormat::Nv12 { dither: true }, lease: false };
            let (_, pictures) = cx.tile_movie(comp, &order, None, (Channels::Rgb, comp.width, comp.height), surface).unwrap();
            assert!(!Arc::ptr_eq(&pictures[0], &pictures[1]));
            assert!(Arc::ptr_eq(&pictures[2], &pictures[3]));
            for (k, actual) in order.into_iter().zip(pictures) {
                let img = full.comp_frame(id, rate.tick_of(k as i64));
                let expected = surface.pack(&cx, comp, &img, Channels::Rgb, comp.width, comp.height);
                assert!(matches!(actual.as_ref(), Pixels::Surface(SurfaceFormat::Nv12 { dither: true }, _)));
                assert_eq!(surface_bytes(&actual), surface_bytes(&expected), "{color_depth:?} frame {k}");
            }
            for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
                let input = Input::Yuv420(codes.into());
                let (_, pictures) = cx.tile_movie(comp, &order, None, (Channels::Rgb, comp.width, comp.height), input).unwrap();
                assert!(!Arc::ptr_eq(&pictures[0], &pictures[1]));
                assert!(Arc::ptr_eq(&pictures[2], &pictures[3]));
                for (k, actual) in order.into_iter().zip(pictures) {
                    let img = full.comp_frame(id, rate.tick_of(k as i64));
                    let expected = input.pack(&cx, comp, &img, Channels::Rgb, comp.width, comp.height);
                    let (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) = (actual.as_ref(), expected) else { panic!() };
                    assert_eq!(*got, want, "depth {color_depth:?}, codes {codes:?}, frame {k}");
                }
            }
        }
    }

    #[test]
    fn one_fractional_sample_or_dense_dither_declines_the_batch() {
        let (mut project, id) = scene(BitDepth::Bpc32);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let run = |project: &Project, input| {
            let job = job(project, id, &settings, &output);
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            cx.tile_movie(comp, &[0, 1, 2], None, (Channels::Rgb, comp.width, comp.height), input)
        };
        let deep = Input::Main10 { share_with_gop: false };
        assert!(run(&project, deep).is_some());
        assert!(run(&project, Input::Yuv420(Yuv420::default())).is_none());
        assert!(run(&project, Input::Surface { format: SurfaceFormat::Nv12 { dither: true }, lease: false }).is_none());
        assert!(run(&project, Input::ByteSurface(ByteSurface::P010Le)).is_none());
        let card = &mut project.comp_mut(id).unwrap().layers[2];
        card.props.prop_mut("transform/position").unwrap().keys[1].value = Value::Vec3([23.75, 16.5, 0.0]);
        assert!(run(&project, deep).is_none());
    }
}
