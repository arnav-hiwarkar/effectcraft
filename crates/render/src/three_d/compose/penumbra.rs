//! A soft shadow can read up to 225 samples per ray. Skip the grid only when
//! every possible tap gives the same coverage and colour cannot affect the result.

use std::sync::atomic::{AtomicU8, Ordering};

use super::{Image, Item, shadow_taps};

const SIDE: usize = 8;
const UNKNOWN: u8 = 0;
const CLEAR: u8 = 1;
const OPAQUE: u8 = 2;
const MIXED: u8 = 3;

pub(super) struct FlatMap {
    cols: usize,
    tiles: Vec<AtomicU8>,
}

impl FlatMap {
    fn new(img: &Image) -> Self {
        let cols = (img.width as usize).div_ceil(SIDE);
        let count = cols * (img.height as usize).div_ceil(SIDE);
        Self { cols, tiles: (0..count).map(|_| AtomicU8::new(UNKNOWN)).collect() }
    }

    fn tile(&self, img: &Image, x: usize, y: usize) -> u8 {
        let slot = &self.tiles[y * self.cols + x];
        let cached = slot.load(Ordering::Relaxed);
        if cached != UNKNOWN {
            return cached;
        }
        let (w, h) = (img.width as usize, img.height as usize);
        let (left, top) = (x * SIDE, y * SIDE);
        let (mut clear, mut solid) = (true, true);
        for row in top..(top + SIDE).min(h) {
            for p in &img.data[row * w + left..row * w + (left + SIDE).min(w)] {
                clear &= p[3] == 0.0;
                // Extreme finite colours can overflow bilinear differences and produce
                // NaN even with transmission zero. Keep the grid for those too.
                solid &= p[3] == 1.0 && p[..3].iter().all(|v| v.abs() <= f32::MAX / 16.0);
                if !clear && !solid {
                    break;
                }
            }
            if !clear && !solid {
                break;
            }
        }
        let state = if clear {
            CLEAR
        } else if solid {
            OPAQUE
        } else {
            MIXED
        };
        // The image is immutable. Concurrent readers can compute the same byte twice.
        slot.store(state, Ordering::Relaxed);
        state
    }

    fn over(&self, img: &Image, (x0, x1): (i64, i64), (y0, y1): (i64, i64)) -> u8 {
        let (w, h) = (i64::from(img.width), i64::from(img.height));
        if x1 <= 0 || y1 <= 0 || x0 >= w || y0 >= h || img.is_empty() {
            return CLEAR;
        }
        // An exterior tap sees transparency. Bound the tile work even for extreme transforms.
        let mut state = if x0 < 0 || y0 < 0 || x1 > w || y1 > h { CLEAR } else { UNKNOWN };
        let cols = x0.max(0) as usize / SIDE..(x1.min(w) as usize).div_ceil(SIDE);
        let rows = y0.max(0) as usize / SIDE..(y1.min(h) as usize).div_ceil(SIDE);
        if cols.len().saturating_mul(rows.len()) > 100 {
            return MIXED;
        }
        for y in rows {
            for x in cols.clone() {
                let tile = self.tile(img, x, y);
                if tile == MIXED || (state != UNKNOWN && tile != state) {
                    return MIXED;
                }
                state = tile;
            }
        }
        state
    }
}

pub(super) fn flat_alpha(c: &Item, hx: f64, hy: f64, r: f64) -> Option<f32> {
    let radius = r * c.buf.scale;
    if !(2.25..=32.0).contains(&radius) || !c.opacity.is_finite() || c.buf.scale <= 0.0 {
        return None;
    }
    let n = shadow_taps(radius);
    let step = 2.0 * r / f64::from(n);
    let reach = f64::from(n / 2) * step;
    // Use the grid's endpoints and the texel sampler's coordinate arithmetic.
    let grow = if c.bicubic { 3 } else { 2 };
    let span = |hit: f64, offset: f64| {
        let lo = (hit - reach) * c.buf.scale + offset;
        let hi = (hit + reach) * c.buf.scale + offset;
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        Some((((lo - 0.5).floor() as i64).saturating_sub(grow), ((hi - 0.5).floor() as i64).saturating_add(1 + grow)))
    };
    let x = span(hx, c.buf.offset[0])?;
    let y = span(hy, c.buf.offset[1])?;
    let img = &c.buf.img;
    let flat = c.flat.get_or_init(|| FlatMap::new(img));
    match flat.over(img, x, y) {
        CLEAR => Some(0.0),
        OPAQUE if !c.bicubic && c.mat.light_transmission == 0.0 => {
            // Repeating the additions preserves their rounding at partial opacity.
            let w = 1.0 / (n * n) as f32;
            Some((0..n * n).fold(0.0f32, |a, _| a + w))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_hole_or_an_exterior_tap_requires_the_grid() {
        let mut img = Image::new(25, 17);
        img.data.fill([1.0; 4]);
        img.set(15, 8, [0.0; 4]);
        let map = FlatMap::new(&img);
        assert_eq!(map.over(&img, (16, 25), (0, 17)), OPAQUE);
        assert_eq!(map.over(&img, (15, 25), (0, 17)), MIXED);
        assert_eq!(map.over(&img, (16, 26), (0, 17)), MIXED);
        assert_eq!(map.over(&img, (25, 30), (0, 17)), CLEAR);
    }
}
