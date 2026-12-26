//! Crop-aware Catmull-Rom sampling in the original premultiplied float grid.

use super::{Image, Px};
use rayon::prelude::*;
use std::ops::Range;

type Taps = (i64, [f32; 4]);

/// A resize plan shared by the float renderer and deep plane writer.
pub struct BicubicCrop<'a> {
    image: &'a Image,
    columns: Vec<Taps>,
    rows: Vec<Taps>,
    xs: Range<i64>,
    ys: Range<i64>,
    spans: Option<Vec<Range<usize>>>,
}

/// A coverage-only plan. Its skipped columns can contain hidden RGB,
/// so they must never be used to trim a colour render.
pub struct BicubicCoverage<'a>(BicubicCrop<'a>);

impl BicubicCoverage<'_> {
    /// Coverage is zero outside this span. Like the colour plan, a dense
    /// fallback is valid when no support table could be allocated.
    pub fn active_columns(&self, row: usize) -> Range<usize> {
        self.0.active_columns(row)
    }

    #[inline]
    pub fn sample(&self, col: usize, row: usize) -> f32 {
        self.0.sample(col, row)[3]
    }
}

impl Image {
    /// Sample a bicubic resize of a virtual crop. Coordinates and weights
    /// belong to the cropped image. A tap must lie inside both the crop and
    /// the original image to contribute, including when the crop adds padding.
    /// The caller handles large reductions requiring a prefilter.
    pub fn bicubic_crop_sampler(&self, origin: (i32, i32), crop: (u32, u32), size: (u32, u32)) -> Option<BicubicCrop<'_>> {
        self.bicubic_plan(origin, crop, size, |p| *p != [0.0; 4])
    }

    /// Use only for a matte. A nonzero alpha, however small, keeps its
    /// neighbourhood. NaN and negative coverage also need the original taps.
    pub fn bicubic_coverage_sampler(&self, origin: (i32, i32), crop: (u32, u32), size: (u32, u32)) -> Option<BicubicCoverage<'_>> {
        self.bicubic_plan(origin, crop, size, |p| p[3] != 0.0).map(BicubicCoverage)
    }

    fn bicubic_plan(
        &self,
        (left, top): (i32, i32),
        (cw, ch): (u32, u32),
        (w, h): (u32, u32),
        live: impl Fn(&Px) -> bool + Copy + Sync,
    ) -> Option<BicubicCrop<'_>> {
        if [cw, ch, w, h].contains(&0) || self.data.len() != (self.width as usize).checked_mul(self.height as usize)? {
            return None;
        }
        let axis = |src: u32, dst: u32, origin: i64| {
            let scale = src as f64 / dst as f64;
            let mut taps = Vec::new();
            taps.try_reserve_exact(dst as usize).ok()?;
            for i in 0..dst {
                let (start, weights) = Self::cubic_taps(((i as f64 + 0.5) * scale).clamp(0.5, src as f64 - 0.5));
                taps.push((start + origin, weights));
            }
            Some(taps)
        };
        let (l, t) = (i64::from(left), i64::from(top));
        let columns = axis(cw, w, l)?;
        let rows = axis(ch, h, t)?;
        let xs = l.max(0)..(l + i64::from(cw)).min(i64::from(self.width));
        let ys = t.max(0)..(t + i64::from(ch)).min(i64::from(self.height));
        let spans = active_spans(self, &xs, &ys, &columns, &rows, live);
        Some(BicubicCrop { image: self, columns, rows, xs, ys, spans })
    }

    /// Bicubic resize with sample centres clamped to the image and transparent
    /// exterior taps. The caller handles any prefilter needed for large reductions.
    pub fn resize_bicubic(&self, w: u32, h: u32) -> Image {
        if self.is_empty() || w == 0 || h == 0 {
            return Image::new(w, h);
        }
        if let Some(plan) = self.bicubic_crop_sampler((0, 0), (self.width, self.height), (w, h)) {
            return plan.render();
        }
        // If the tap tables cannot be reserved, keep the same scalar order.
        let mut out = Image::new(w, h);
        let sx = self.width as f64 / w as f64;
        let sy = self.height as f64 / h as f64;
        out.rows_mut().for_each(|(y, row)| {
            let fy = ((y as f64 + 0.5) * sy).clamp(0.5, self.height as f64 - 0.5);
            for (x, p) in row.iter_mut().enumerate() {
                let fx = ((x as f64 + 0.5) * sx).clamp(0.5, self.width as f64 - 0.5);
                *p = self.sample_bicubic(fx, fy);
                p[3] = p[3].min(1.0);
            }
        });
        out
    }
}

impl BicubicCrop<'_> {
    /// Columns outside this interval are known to yield transparent black.
    pub fn active_columns(&self, row: usize) -> Range<usize> {
        if row >= self.rows.len() {
            return 0..0;
        }
        self.spans.as_ref().map_or(0..self.columns.len(), |spans| spans[row].clone())
    }

    /// Sample one output pixel. Retain the order used by Image::sample_bicubic.
    #[inline]
    pub fn sample(&self, col: usize, row: usize) -> Px {
        let (Some(&(x, wx)), Some(&(y, wy))) = (self.columns.get(col), self.rows.get(row)) else { return [0.0; 4] };
        let (xs, ys) = (&self.xs, &self.ys);
        let img = self.image;
        let mut p = if x >= xs.start && x + 4 <= xs.end && y >= ys.start && y + 4 <= ys.end {
            img.bicubic_inside((x, wx), (y, wy))
        } else {
            Image::bicubic_read(wx, wy, |i, j| {
                let (sx, sy) = (x + i as i64, y + j as i64);
                if xs.contains(&sx) && ys.contains(&sy) { img.data[img.idx(sx as u32, sy as u32)] } else { [0.0; 4] }
            })
        };
        p[3] = p[3].min(1.0);
        p
    }

    /// Leave proven transparent margins at the allocation's initial zero.
    pub fn render(&self) -> Image {
        let mut out = Image::new(self.columns.len() as u32, self.rows.len() as u32);
        out.rows_mut().for_each(|(y, row)| {
            let span = self.active_columns(y);
            for (x, pixel) in span.clone().zip(&mut row[span]) {
                *pixel = self.sample(x, y);
            }
        });
        out
    }
}

/// For each output row, find the columns whose four source taps can hit
/// any live sample in any of the four input rows.
fn active_spans(
    img: &Image,
    xs: &Range<i64>,
    ys: &Range<i64>,
    columns: &[Taps],
    rows: &[Taps],
    live: impl Fn(&Px) -> bool + Copy + Sync,
) -> Option<Vec<Range<usize>>> {
    let (w, h) = (columns.len(), rows.len());
    if w.saturating_mul(h) < 4096 || xs.end - xs.start > 4 * w as i64 || ys.end - ys.start > 4 * h as i64 {
        return None;
    }
    let mut spans = Vec::new();
    spans.try_reserve_exact(h).ok()?;
    if xs.is_empty() || ys.is_empty() {
        spans.resize(h, 0..0);
        return Some(spans);
    }
    let mut bounds = Vec::new();
    let count = (ys.end - ys.start) as usize;
    bounds.try_reserve_exact(count).ok()?;
    bounds.resize(count, None);
    bounds.par_iter_mut().enumerate().for_each(|(i, bound)| {
        let start = (ys.start as usize + i) * img.width as usize;
        let row = &img.data[start + xs.start as usize..start + xs.end as usize];
        if let Some(left) = row.iter().position(live) {
            let right = row.iter().rposition(live).unwrap_or(left);
            *bound = Some((xs.start + left as i64, xs.start + right as i64));
        }
    });
    for &(y, _) in rows {
        let (mut left, mut right) = (xs.end, xs.start - 1);
        for sy in y.max(ys.start)..(y + 4).min(ys.end) {
            if let Some((l, r)) = bounds[(sy - ys.start) as usize] {
                left = left.min(l);
                right = right.max(r);
            }
        }
        let span = if left > right {
            0..0
        } else {
            // Horizontal starts are monotone, including clamped end pixels.
            let first = columns.partition_point(|&(x, _)| x + 3 < left);
            let end = columns.partition_point(|&(x, _)| x <= right);
            first..end
        };
        spans.push(span);
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_spans_ignore_hidden_rgb_but_keep_the_whole_alpha_footprint() -> Result<(), &'static str> {
        let mut src = Image::filled(199, 117, [2.0, 0.0, 0.75, 0.0]);
        for (x, y, a) in [(0, 4, 0.7), (61, 30, -0.1), (64, 31, 0.8), (67, 33, f32::NAN), (181, 91, 1.0e-13)] {
            src.set(x, y, [0.0, f32::NAN, 0.0, a]);
        }
        let (w, h) = (159, 91);
        let colour = src.bicubic_crop_sampler((-1, 3), (195, 111), (w, h)).ok_or("missing colour plan")?;
        let matte = src.bicubic_coverage_sampler((-1, 3), (195, 111), (w, h)).ok_or("missing coverage plan")?;
        let staged = src.crop(-1, 3, 195, 111);
        let (sx, sy) = (195.0 / f64::from(w), 111.0 / f64::from(h));
        let (mut dense, mut active) = (0, 0);
        for y in 0..h as usize {
            let span = matte.active_columns(y);
            dense += colour.active_columns(y).len();
            active += span.len();
            for x in 0..w as usize {
                let expected = staged.sample_bicubic((x as f64 + 0.5) * sx, (y as f64 + 0.5) * sy)[3].min(1.0);
                let actual = if span.contains(&x) { matte.sample(x, y) } else { 0.0 };
                assert_eq!(actual.to_bits(), expected.to_bits(), "at {x},{y}");
            }
        }
        assert!(active > 0 && active * 10 < dense);
        Ok(())
    }

    #[test]
    fn sparse_crops_preserve_subpixel_taps_and_hidden_colour() -> Result<(), &'static str> {
        let mut src = Image::new(195, 107);
        // Different live rows, including the boundaries and a very faint fringe.
        for (x, y, p) in [
            (0, 4, [8.0, 0.0, 0.0, 1.0]),
            (2, 3, [1.5, 0.8, 0.1, 0.7]),
            (36, 44, [0.1, 0.2, 0.3, 0.0]),
            (128, 45, [0.0, 0.0, 0.0, 1.0e-12]),
            (171, 69, [f32::NAN, 0.25, -1.0, 0.5]),
            (192, 103, [0.0, 0.0, 0.8, 1.0]),
        ] {
            src.set(x, y, p);
        }
        for ((left, top), (cw, ch), (w, h)) in [
            ((2, 3), (191, 101), (151, 81)),
            ((-7, -3), (214, 113), (321, 207)),
            ((300, -1), (99, 95), (97, 93)),
            ((0, 0), (195, 107), (203, 163)),
        ] {
            let plan = src.bicubic_crop_sampler((left, top), (cw, ch), (w, h)).ok_or("missing plan")?;
            let active: usize = (0..h as usize).map(|y| plan.active_columns(y).len()).sum();
            assert!(active * 10 < w as usize * h as usize);
            let actual = plan.render();
            let staged = src.crop(i64::from(left), i64::from(top), cw, ch);
            let (sx, sy) = (cw as f64 / w as f64, ch as f64 / h as f64);
            for y in 0..h {
                for x in 0..w {
                    let fx = ((x as f64 + 0.5) * sx).clamp(0.5, cw as f64 - 0.5);
                    let fy = ((y as f64 + 0.5) * sy).clamp(0.5, ch as f64 - 0.5);
                    let mut expected = staged.sample_bicubic(fx, fy);
                    expected[3] = expected[3].min(1.0);
                    assert_eq!(actual.data[actual.idx(x, y)].map(f32::to_bits), expected.map(f32::to_bits), "at {x},{y}");
                }
            }
        }
        Ok(())
    }
}
