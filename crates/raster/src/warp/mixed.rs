//! Layers that move while the shutter is open or are seen through a track matte, made a row at a
//! time where they are drawn: no picture of the canvas' size is needed for the samples, the layer
//! alone, or its matte.

use std::sync::Arc;

use effectcraft_color::{BlendMode, blend_pixel, luminance};
use effectcraft_geom::{Mat3, Rect};
use rayon::prelude::{IndexedParallelIterator, ParallelIterator, ParallelSliceMut};

use super::{AffineRow, ClearTiles, Each, Landing, Mix, Over, RowSpan, Sampling, WarpOpts, half, is_whole_shift, warp_level};
use crate::over::{Dot, faded, is_clear};
use crate::{Image, Px, hash_noise};

/// How a matte's pixels hide a layer's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matte {
    Alpha,
    AlphaInverted,
    Luma,
    LumaInverted,
}

impl Matte {
    /// Is the layer hidden where the matte is not?
    fn hides_outside(self) -> bool {
        matches!(self, Matte::Alpha | Matte::Luma)
    }

    /// How much of the layer shows at a matte's pixel.
    #[inline(always)]
    pub fn shows(self, p: &Px) -> f32 {
        match self {
            Matte::Alpha => p[3],
            Matte::AlphaInverted => 1.0 - p[3],
            Matte::Luma => luminance(p[0], p[1], p[2]),
            Matte::LumaInverted => 1.0 - luminance(p[0], p[1], p[2]),
        }
        .clamp(0.0, 1.0)
    }

    fn hide(self, row: &mut [Px], matte: &[Px]) {
        for (p, m) in row.iter_mut().zip(matte) {
            let shows = self.shows(m);
            *p = p.map(|v| v * shows);
        }
    }
}

/// A picture on a canvas: placed once, or at several moments of the shutter, of which each counts
/// the same.
pub struct Placed<S> {
    src: S,
    /// The source at half the size, at a quarter and so on, as far as a moment needs it.
    reduced: Vec<Image>,
    /// Clear tiles of the source and of those, where a moment looks at them.
    clear: Vec<Option<Arc<ClearTiles>>>,
    moments: Vec<Moment>,
    /// What each of several moments counts.
    weight: Option<f32>,
    sampling: Sampling,
}

/// Where a picture is at a moment of the shutter.
struct Moment {
    inv: Mat3,
    level: usize,
    land: Landing,
}

impl<S: AsRef<Image>> Placed<S> {
    /// On a `width` x `height` canvas. `None`: not placed by affine maps alone, or there is no picture.
    pub fn new(
        (width, height): (u32, u32),
        src: S,
        clear: impl FnOnce() -> Option<Arc<ClearTiles>>,
        matrices: &[Mat3],
        sampling: Sampling,
        clip: Option<Rect>,
    ) -> Option<Placed<S>> {
        let img = src.as_ref();
        if width == 0 || height == 0 || img.is_empty() || matrices.is_empty() {
            return None;
        }
        let (mut reduced, mut moments) = (Vec::new(), Vec::new());
        for m in matrices {
            let mut inv = m.inverse().filter(|inv| m.is_affine() && inv.is_affine())?;
            let level = warp_level(m, &mut inv, img.width, img.height);
            if !inv.is_affine() {
                return None;
            }
            let Some(land) = Landing::new((width, height), img, m, clip) else { continue };
            while reduced.len() < level {
                reduced.push(half(reduced.last().unwrap_or(img)));
            }
            moments.push(Moment { inv, level, land });
        }
        let looks = |level: usize| sampling == Sampling::Bilinear && moments.iter().any(|m| m.level == level && !is_whole_shift(&m.inv));
        let mut tiles = vec![looks(0).then(|| clear().filter(|c| c.size == (img.width, img.height)).unwrap_or_else(|| Arc::new(ClearTiles::new(img))))];
        tiles.extend(reduced.iter().enumerate().map(|(i, img)| looks(i + 1).then(|| Arc::new(ClearTiles::new(img)))));
        let weight = (matrices.len() > 1).then(|| 1.0 / matrices.len() as f32);
        Some(Placed { src, reduced, clear: tiles, moments, weight, sampling })
    }

    /// Bytes of the pictures it keeps.
    fn bytes(&self) -> usize {
        self.reduced.iter().chain([self.src.as_ref()]).map(|img| std::mem::size_of_val(img.data.as_slice())).sum()
    }

    /// The rows and columns it may draw.
    fn area(&self) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let hull = |of: fn(&Landing) -> &std::ops::Range<usize>| {
            let ends = || self.moments.iter().map(|m| of(&m.land));
            ends().map(|r| r.start).min().unwrap_or(0)..ends().map(|r| r.end).max().unwrap_or(0)
        };
        (hull(|l| &l.y), hull(|l| &l.cols))
    }

    /// Adds the moments, one after the other, to `row`: the columns from `left` on of row `y`, where
    /// nothing was drawn yet. Which it changed.
    fn add(&self, y: usize, left: usize, row: &mut [Px]) -> RowSpan {
        let mut changed = RowSpan::NONE;
        for m in self.moments.iter().filter(|m| m.land.y.contains(&y)) {
            let cols = m.land.cols.start.max(left)..m.land.cols.end.min(left + row.len());
            if cols.is_empty() {
                continue;
            }
            let at = AffineRow {
                img: m.level.checked_sub(1).and_then(|i| self.reduced.get(i)).unwrap_or(self.src.as_ref()),
                clear: self.clear.get(m.level).and_then(|c| c.as_deref()),
                inv: &m.inv,
                sampling: self.sampling,
                opacity: 1.0,
                levels: None,
                x0: m.land.x.start,
                x1: m.land.x.end,
                cols,
                left,
            };
            let drawn = match self.weight {
                Some(k) => at.draw(y, row, &Each(|d: Px, s: Px, _, _| [d[0] + s[0] * k, d[1] + s[1] * k, d[2] + s[2] * k, d[3] + s[3] * k])),
                None => at.draw(y, row, &Each(|_: Px, s: Px, _, _| s)),
            };
            if drawn.a < drawn.b {
                changed = RowSpan { a: changed.a.min(drawn.a), b: changed.b.max(drawn.b) };
            }
        }
        changed
    }

    /// The picture alone, faded to `opacity`, as [`Placed::add`] takes its place: drawn over nothing.
    fn alone(&self, y: usize, left: usize, row: &mut [Px], opacity: f32) -> RowSpan {
        let changed = self.add(y, left, row);
        if changed.a < changed.b {
            for p in &mut row[changed.a - left..changed.b - left] {
                *p = if is_clear(p) { [0.0; 4] } else { crate::over::over([0.0; 4], faded(*p, opacity)) };
            }
        }
        changed
    }
}

impl<S: AsRef<Image> + Sync> Placed<S> {
    /// The sum of all moments on `dst`, which is clear and has the size they were placed for.
    pub fn draw(&self, dst: &mut Image) {
        let width = dst.width.max(1) as usize;
        let (rows, _) = self.area();
        dst.data.par_chunks_mut(width).enumerate().skip(rows.start).take(rows.len()).for_each(|(y, row)| {
            self.add(y, 0, row);
        });
    }
}

/// A layer to draw later (see [`super::draw_warps`]) that is more than one placement of one picture.
pub struct Mixed<S> {
    layer: Placed<S>,
    matte: Option<(Placed<S>, Matte, f32)>,
    mode: BlendMode,
    opacity: f32,
    seed: u32,
    quantize: Option<f32>,
    y: std::ops::Range<usize>,
    cols: std::ops::Range<usize>,
}

impl<S: AsRef<Image>> Mixed<S> {
    /// `layer`, seen through `matte` (of that opacity) if there is one, blended by the mode, opacity
    /// and seed of `opts`. What it draws is rounded to `quantize`. `None`: a stencil changes what it
    /// does not cover too.
    pub fn new(layer: Placed<S>, matte: Option<(Placed<S>, Matte, f32)>, opts: &WarpOpts, quantize: Option<f32>) -> Option<Mixed<S>> {
        if opts.mode.is_stencil() {
            return None;
        }
        let (mut y, mut cols) = layer.area();
        if let Some((matte, how, _)) = &matte
            && how.hides_outside()
        {
            let (rows, columns) = matte.area();
            y = y.start.max(rows.start)..y.end.min(rows.end);
            cols = cols.start.max(columns.start)..cols.end.min(columns.end);
        }
        Some(Mixed { layer, matte, mode: opts.mode, opacity: opts.opacity, seed: opts.seed, quantize, y, cols })
    }

    pub(super) fn bytes(&self) -> usize {
        self.layer.bytes() + self.matte.as_ref().map_or(0, |(matte, ..)| matte.bytes())
    }

    pub(super) fn quantize(&self) -> Option<f32> {
        self.quantize
    }

    pub(super) fn touches(&self, rows: std::ops::Range<usize>) -> bool {
        !self.cols.is_empty() && self.y.start < rows.end && rows.start < self.y.end
    }

    /// [`super::Warp::band`].
    pub(super) fn band<D: Dot>(&self, top: usize, band: &mut [D], width: usize) {
        let left = self.cols.start;
        let mut row = vec![[0.0; 4]; self.cols.len()];
        let mut through = vec![[0.0; 4]; if self.matte.is_some() { row.len() } else { 0 }];
        for (y, to) in (top..).zip(band.chunks_exact_mut(width)).filter(|(y, _)| self.y.contains(y)) {
            let drawn = match &self.matte {
                None => self.layer.add(y, left, &mut row),
                Some((matte, how, opacity)) => {
                    let shown = matte.alone(y, left, &mut through, *opacity);
                    let part = if how.hides_outside() { shown.a..shown.b } else { left..self.cols.end };
                    if part.is_empty() {
                        continue;
                    }
                    let inside = part.start - left..part.end - left;
                    let drawn = self.layer.alone(y, part.start, &mut row[inside], 1.0);
                    if drawn.a < drawn.b {
                        let drawn = drawn.a - left..drawn.b - left;
                        how.hide(&mut row[drawn.clone()], &through[drawn]);
                    }
                    if shown.a < shown.b {
                        through[shown.a - left..shown.b - left].fill([0.0; 4]);
                    }
                    drawn
                }
            };
            if drawn.a >= drawn.b {
                continue;
            }
            let row = &mut row[drawn.a - left..drawn.b - left];
            self.blend(&mut to[drawn.a..drawn.b], row, (drawn.a, y));
            row.fill([0.0; 4]);
        }
    }

    fn blend<D: Dot>(&self, to: &mut [D], row: &[Px], at: (usize, usize)) {
        let (opacity, levels) = (self.opacity, self.quantize.map(|l| (l, 1.0 / l)));
        match self.mode {
            BlendMode::Normal => Over.run(to, row, at, opacity, levels),
            mode @ (BlendMode::Dissolve | BlendMode::DancingDissolve) => {
                let seed = self.seed;
                Each(|d: Px, s: Px, x: u32, y: u32| blend_pixel(mode, d, s, hash_noise(x, y, seed))).run(to, row, at, opacity, levels);
            }
            mode => Each(|d: Px, s: Px, _: u32, _: u32| blend_pixel(mode, d, s, 0.5)).run(to, row, at, opacity, levels),
        }
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_geom::vec2;

    use super::{BlendMode, Image, Mat3, Matte, Mixed, ParallelIterator, Placed, Rect, Sampling, WarpOpts};
    use crate::warp::{Later, WarpSource, composite_warp_changed, draw_warps, draw_warps_bytes};

    const SIZE: (u32, u32) = (160, 110);

    // The compositor multiplies by the rounded reciprocal. Image::quantize divides
    // instead, which can change a float bit even in untouched background pixels.
    fn canvas_round(img: &mut Image) {
        for p in &mut img.data {
            crate::quantize_px(p, 255.0, 1.0 / 255.0);
        }
    }

    /// A soft disc with a clear middle, rounded as an 8 bpc layer is.
    fn disc(w: u32, h: u32, tint: [f32; 3]) -> Image {
        let mut img = Image::new(w, h);
        let r = f64::from(w.min(h)) / 2.0;
        img.rows_mut().for_each(|(y, row)| {
            for (x, p) in row.iter_mut().enumerate() {
                let far = (x as f64 - f64::from(w) / 2.0).hypot(y as f64 - f64::from(h) / 2.0) / r;
                let a = (if far < 0.4 { 0.0 } else { (1.0 - far) * 3.0 }).clamp(0.0, 1.0) as f32;
                *p = [tint[0] * a, tint[1] * a * (x as f32 / w as f32), tint[2] * a, a];
            }
        });
        canvas_round(&mut img);
        img
    }

    /// The layer as it is drawn in whole pictures of the canvas.
    fn whole(src: &Image, matrices: &[Mat3], opacity: f32, sampling: Sampling) -> Image {
        let mut alone = Image::new(SIZE.0, SIZE.1);
        if let [m] = matrices {
            composite_warp_changed(&mut alone, src, m, &WarpOpts { sampling, opacity, ..Default::default() }, None);
            return alone;
        }
        let mut sum = Image::new(SIZE.0, SIZE.1);
        let mut source = WarpSource::new(src);
        for m in matrices {
            source.accumulate(&mut sum, m, sampling, 1.0 / matrices.len() as f32);
        }
        alone.blend_from(&sum, BlendMode::Normal, opacity, 0);
        alone
    }

    fn place<'a>(src: &'a Image, matrices: &[Mat3], sampling: Sampling, clip: Option<Rect>) -> Placed<&'a Image> {
        Placed::new(SIZE, src, || None, matrices, sampling, clip).unwrap()
    }

    #[test]
    fn rows_made_where_they_are_drawn_match_whole_pictures() {
        let (layer, matte) = (disc(150, 97, [0.9, 0.8, 0.2]), disc(90, 120, [0.4, 1.0, 0.7]));
        let at = |x: f64, turn: f64, scale: f64| {
            Mat3::translate(vec2(80.0 + x, 55.0)) * Mat3::rotate_deg(turn) * Mat3::scale(vec2(scale, scale)) * Mat3::translate(vec2(-60.0, -45.0))
        };
        // (one goes from half the size to a quarter, one leaves the canvas)
        let shutter =
            |far: f64, scale: f64| (0..7).map(|i| at(far * f64::from(i), 9.0 * f64::from(i), scale * (1.0 - 0.09 * f64::from(i)))).collect::<Vec<_>>();
        let still = vec![Mat3::translate(vec2(11.0, -6.0))];
        let ways = [still, vec![at(0.3, 20.0, 1.1)], shutter(4.7, 1.2), shutter(1.3, 0.55), shutter(40.0, 1.0)];
        let mut below = disc(160, 110, [0.2, 0.3, 1.0]);
        below.data[..4000].fill([0.2, 0.4, 0.6, 1.0]);
        canvas_round(&mut below);
        let kinds = [None, Some(Matte::Alpha), Some(Matte::AlphaInverted), Some(Matte::Luma), Some(Matte::LumaInverted)];
        let blends = [(BlendMode::Normal, 1.0), (BlendMode::Normal, 0.6), (BlendMode::Screen, 0.8), (BlendMode::Dissolve, 0.7), (BlendMode::Color, 1.0)];
        for (i, matrices) in ways.iter().enumerate() {
            for (j, over) in ways.iter().enumerate() {
                for how in kinds {
                    let (mode, opacity) = blends[(i + j) % blends.len()];
                    let sampling = [Sampling::Bilinear, Sampling::Bicubic, Sampling::Nearest][(i + 2 * j) % 3];
                    let mut want = below.clone();
                    let alone = match how {
                        None => {
                            let mut sum = Image::new(SIZE.0, SIZE.1);
                            let mut source = WarpSource::new(&layer);
                            for m in matrices {
                                source.accumulate(&mut sum, m, sampling, 1.0 / matrices.len() as f32);
                            }
                            sum
                        }
                        Some(how) => {
                            let mut alone = whole(&layer, matrices, 1.0, sampling);
                            let matte = whole(&matte, over, 0.9, Sampling::Bilinear);
                            how.hide(&mut alone.data, &matte.data);
                            alone
                        }
                    };
                    want.blend_from(&alone, mode, opacity, 5);
                    canvas_round(&mut want);
                    let clip = Rect::new(31.0, 17.0, 120.0, 90.0);
                    for clip in [None, Some(clip)] {
                        let through = how.map(|how| (place(&matte, over, Sampling::Bilinear, clip), how, 0.9));
                        let opts = WarpOpts { mode, opacity, seed: 5, ..Default::default() };
                        let mixed = Mixed::new(place(&layer, matrices, sampling, clip), through, &opts, Some(255.0)).unwrap();
                        let later = [Later::Mixed(Box::new(mixed))];
                        let mut bytes: Vec<[u8; 4]> = below.data.iter().map(|p| crate::quantize_px_u8(*p)).collect();
                        draw_warps_bytes(&mut bytes, SIZE.0, &later, None);
                        let mut floats = below.clone();
                        draw_warps(&mut floats, &later);
                        for (k, want) in want.data.iter().enumerate() {
                            let (x, y) = ((k % 160) as f64, (k / 160) as f64);
                            let seen = clip.is_none_or(|c| x >= c.x0 && x < c.x1 && y >= c.y0 && y < c.y1);
                            let want = if seen { want } else { &below.data[k] };
                            let place = format!("layer {i}, matte {j} {how:?}, {mode:?}, clip {}, at {x}, {y}", clip.is_some());
                            assert_eq!(floats.data[k].map(f32::to_bits), want.map(f32::to_bits), "{place}");
                            assert_eq!(crate::expand_u8(bytes[k]), *want, "{place}");
                        }
                    }
                }
            }
        }
    }
}
