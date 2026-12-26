//! Baseline 4:4:4 JPEG sequences. The header and tables come from the image encoder.
//! Large scans restart on block-row boundaries so workers can code separate bands.
//! A repeated solid block needs only its DC differences and end-of-block codes.

use std::io::Write;

use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, ImageError};

const SIDE: usize = 8;
/// A block's coefficients or samples, eight at a time.
type Block = [[i32; SIDE]; SIDE];

/// Dimensions and quality are fixed for a sequence. Derive the header
/// and coding tables once, before the parallel frame loop. Predictors and
/// restart indices, in contrast, are local to each file.
pub(super) struct Encoder {
    size: (u32, u32),
    quality: u8,
    header: Option<Box<(Vec<u8>, Tables)>>,
}

fn invalid() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid JPEG dimensions")
}

impl Encoder {
    pub(super) fn new(w: u32, h: u32, quality: u8) -> Result<Self, ImageError> {
        let sides = u16::try_from(w).ok().zip(u16::try_from(h).ok()).filter(|(w, h)| *w > 0 && *h > 0);
        let size = sides.ok_or_else(invalid)?;
        let quality = quality.clamp(1, 100);
        Ok(Self { size: (w, h), quality, header: Tables::new(size, quality).map(Box::new) })
    }

    /// Write the RGB of one RGBA frame.
    pub(super) fn write(&self, mut file: impl Write, px: &[u8]) -> Result<(), ImageError> {
        use rayon::prelude::*;
        let (w, h) = self.size;
        let (px, tail) = px.as_chunks::<4>();
        if !tail.is_empty() || px.len() != w as usize * h as usize {
            return Err(invalid().into());
        }
        let Some((start, tables)) = self.header.as_deref() else {
            // Fall back if the reference encoder changes its table layout.
            let rgb: Vec<u8> = px.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            return JpegEncoder::new_with_quality(file, self.quality).encode(&rgb, w, h, ExtendedColorType::Rgb8);
        };
        let width = w as usize;
        let columns = width.div_ceil(SIDE);
        // At most one very wide block row or about 128K pixels. DRI counts
        // 8x8 MCUs, including the padded rightmost one, and fits in u16.
        let rows = (2048 / columns).max(1);
        let band = width * SIDE * rows;
        if px.len() > band {
            let [hi, lo] = ((columns * rows) as u16).to_be_bytes();
            file.write_all(&start[..tables.sos])?;
            file.write_all(&[0xff, 0xdd, 0, 4, hi, lo])?;
            file.write_all(&start[tables.sos..])?;
        } else {
            file.write_all(start)?;
        }
        // Bound scratch even for the strict in-memory sink. A restart resets
        // all three predictors and starts the next scan segment byte-aligned.
        let mut segment = 0usize;
        for group in px.chunks(band * rayon::current_num_threads().min(4)) {
            let scans: Vec<_> = group.par_chunks(band).map(|part| tables.scan(part, width)).collect();
            for scan in scans {
                if segment != 0 {
                    file.write_all(&[0xff, 0xd0 + ((segment - 1) % 8) as u8])?;
                }
                file.write_all(&scan)?;
                segment += 1;
            }
        }
        file.write_all(&[0xff, 0xd9])?;
        Ok(())
    }
}

/// A Huffman code: its bits and how many.
#[derive(Clone, Copy, Default)]
struct Code {
    bits: u32,
    len: u32,
}

/// The tables of one kind of component.
#[derive(Clone)]
struct ComponentTables {
    /// Quantiser steps in the order of a block, as what to multiply by.
    inverse: [[f32; SIDE]; SIDE],
    dc: [Code; 256],
    ac: [Code; 256],
}

struct Tables {
    sos: usize,
    luma: ComponentTables,
    chroma: ComponentTables,
}

/// The place in a block of each coefficient in the order of coding (T.81, figure 5).
const ZIGZAG: [u8; 64] = {
    let mut order = [0; 64];
    let (mut x, mut y, mut i) = (0usize, 0usize, 0);
    while i < 64 {
        order[i] = (y * SIDE + x) as u8;
        // Odd diagonals go down to the left, even ones up to the right.
        let down = (x + y) % 2 == 1;
        match (down, x, y) {
            (true, _, 7) | (false, _, 0) if x < 7 => x += 1,
            (true, 0, _) | (false, 7, _) => y += 1,
            (true, ..) => (x, y) = (x - 1, y + 1),
            (false, ..) => (x, y) = (x + 1, y - 1),
        }
        i += 1;
    }
    order
};

impl Tables {
    /// The bytes before the coded blocks, and the tables in them. Both come from a small image
    /// written by the encoder this one stands in for.
    fn new((w, h): (u16, u16), quality: u8) -> Option<(Vec<u8>, Tables)> {
        let mut start = Vec::new();
        JpegEncoder::new_with_quality(&mut start, quality).encode(&[0; 192], 8, 8, ExtendedColorType::Rgb8).ok()?;
        let none = ComponentTables { inverse: [[0.0; SIDE]; SIDE], dc: [Code::default(); 256], ac: [Code::default(); 256] };
        let mut tables = [none.clone(), none];
        let mut at = 2;
        let mut components = None;
        let mut seen = 0u8;
        let sos = loop {
            let [0xff, marker, a, b] = *start.get(at..)?.first_chunk::<4>()? else { return None };
            let end = at + 2 + usize::from(u16::from_be_bytes([a, b]));
            let body = start.get_mut(at + 4..end)?;
            match marker {
                // SOF0: precision, height, width
                0xc0 => {
                    // One Y, Cb and Cr block per MCU, with quantisers 0,1,1.
                    let [8, _, _, _, _, 3, y, 0x11, 0, u, 0x11, 1, v, 0x11, 1] = &*body else { return None };
                    components = Some([*y, *u, *v]);
                    body.get_mut(1..3)?.copy_from_slice(&h.to_be_bytes());
                    body.get_mut(3..5)?.copy_from_slice(&w.to_be_bytes());
                }
                // DQT
                0xdb => {
                    let (id, steps) = body.split_first()?;
                    if steps.len() != 64 || steps.contains(&0) {
                        return None;
                    }
                    let inverse = tables.get_mut(usize::from(*id))?.inverse.as_flattened_mut();
                    seen |= 1 << *id;
                    for (place, step) in ZIGZAG.iter().zip(steps) {
                        inverse[usize::from(*place)] = 1.0 / f32::from(*step);
                    }
                }
                // DHT: codes of a length count up, and go on twice as large at the next length
                0xc4 => {
                    let (id, rest) = body.split_first()?;
                    let table = tables.get_mut(usize::from(id & 15))?;
                    let codes = if id >> 4 == 0 { &mut table.dc } else { &mut table.ac };
                    let (counts, values) = rest.split_first_chunk::<16>()?;
                    if id >> 4 > 1 || values.len() != counts.iter().map(|&n| usize::from(n)).sum::<usize>() {
                        return None;
                    }
                    seen |= 1 << (2 + (id & 15) + 2 * (id >> 4));
                    let mut values = values.iter();
                    let mut bits = 0;
                    for (len, count) in (1..).zip(counts) {
                        for value in values.by_ref().take(usize::from(*count)) {
                            codes[usize::from(*value)] = Code { bits, len };
                            bits += 1;
                        }
                        bits <<= 1;
                    }
                }
                0xda => {
                    let [y, u, v] = components?;
                    if seen != 0b11_11_11 || *body != [3, y, 0, u, 0x11, v, 0x11, 0, 63, 0] {
                        return None;
                    }
                    start.truncate(end);
                    break at;
                }
                0xe0..=0xef | 0xfe => {}
                _ => return None,
            }
            at = end;
        };
        let [luma, chroma] = tables;
        Some((start, Tables { sos, luma, chroma }))
    }

    /// The coded blocks between two markers.
    fn scan(&self, px: &[[u8; 4]], w: usize) -> Vec<u8> {
        let h = px.len() / w;
        let mut bits = Bits { out: Vec::with_capacity(px.len() / 8), acc: 0, n: 0 };
        let parts = [&self.luma, &self.chroma, &self.chroma];
        let mut dc = [0; 3];
        // The colour of the last block that had only one, and its DC coefficients.
        let mut flat: Option<([u8; 4], [i32; 3])> = None;
        for y in (0..h).step_by(SIDE) {
            let rows: [&[[u8; 4]]; SIDE] = std::array::from_fn(|i| &px[(y + i).min(h - 1) * w..][..w]);
            for x in (0..w).step_by(SIDE) {
                let block: [[[u8; 4]; SIDE]; SIDE] = rows.map(|row| match row[x..].first_chunk::<SIDE>() {
                    Some(inside) => *inside,
                    None => std::array::from_fn(|i| row[(x + i).min(w - 1)]),
                });
                let first = block[0][0];
                let word = u32::from_ne_bytes(first);
                let one_colour = block.as_flattened().iter().fold(0, |d, p| d | (u32::from_ne_bytes(*p) ^ word)) == 0;
                if let Some((colour, values)) = flat
                    && one_colour
                    && colour == first
                {
                    for ((t, last), value) in parts.iter().zip(&mut dc).zip(values) {
                        bits.dc(t, value - *last);
                        bits.code(t.ac[0]);
                        *last = value;
                    }
                    continue;
                }
                let mut only_dc = true;
                for ((t, last), samples) in parts.iter().zip(&mut dc).zip(components(&block)) {
                    let levels = quantise(&transform(&samples), &t.inverse);
                    bits.dc(t, levels[0][0] - *last);
                    *last = levels[0][0];
                    only_dc &= bits.ac(t, &levels);
                }
                if one_colour && only_dc {
                    flat = Some((first, dc));
                }
            }
        }
        bits.finish()
    }
}

/// Y, Cb and Cr of a block (BT.601, full range, in 1/65536), less 128.
fn components(px: &[[[u8; 4]; SIDE]; SIDE]) -> [Block; 3] {
    let mut out = [[[0; SIDE]; SIDE]; 3];
    let [ys, cbs, crs] = &mut out;
    for (px, (y, (cb, cr))) in px.iter().zip(ys.iter_mut().zip(cbs.iter_mut().zip(crs))) {
        let [r, g, b]: Colours = std::array::from_fn(|c| px.map(|p| i32::from(p[c])));
        const HALF: i32 = (1 << 15) - 1;
        for i in 0..SIDE {
            y[i] = ((19_595 * r[i] + 38_469 * g[i] + 7_471 * b[i] + HALF) >> 16) - 128;
            cb[i] = (-11_059 * r[i] - 21_709 * g[i] + 32_768 * b[i] + HALF) >> 16;
            cr[i] = (32_768 * r[i] - 27_439 * g[i] - 5_329 * b[i] + HALF) >> 16;
        }
    }
    out
}

/// Red, green and blue of a row.
type Colours = [[i32; SIDE]; 3];

fn transposed(b: &Block) -> Block {
    std::array::from_fn(|y| std::array::from_fn(|x| b[x][y]))
}

/// One pass of the DCT over eight columns: `sqrt(2) cos` in 1/8192, the odd rows, and rows 2 and
/// 6, `down` bits smaller after adding what rounds them (`odd`, `even`).
#[inline(always)]
fn pass(v: &Block, down: u32, odd: i32, even: i32, outer: impl Fn(i32) -> i32) -> Block {
    let mut out = [[0; SIDE]; SIDE];
    for i in 0..SIDE {
        let sum = |k: usize| v[k][i] + v[7 - k][i];
        let dif = |k: usize| v[k][i] - v[7 - k][i];
        let (a, b, c, d) = (sum(0) + sum(3), sum(1) + sum(2), sum(0) - sum(3), sum(1) - sum(2));
        out[0][i] = outer(a + b);
        out[4][i] = outer(a - b);
        out[2][i] = (10_703 * c + 4_433 * d + even) >> down;
        out[6][i] = (4_433 * c - 10_704 * d + even) >> down;
        let (a, b, c, d) = (dif(0), dif(1), dif(2), dif(3));
        out[1][i] = (11_363 * a + 9_633 * b + 6_437 * c + 2_260 * d + odd) >> down;
        out[3][i] = (9_633 * a - 2_259 * b - 11_362 * c - 6_436 * d + odd) >> down;
        out[5][i] = (6_437 * a - 11_362 * b + 2_261 * c + 9_633 * d + odd) >> down;
        out[7][i] = (2_260 * a - 6_436 * b + 9_633 * c - 11_363 * d + odd) >> down;
    }
    out
}

/// The DCT coefficients of a block, times eight.
fn transform(samples: &Block) -> Block {
    let rows = pass(&transposed(samples), 11, 1 << 10, 1 << 10, |v| v << 2);
    // (the odd rows round by a sixteenth here: so does the encoder whose files these are)
    pass(&transposed(&rows), 15, 1 << 10, 1 << 14, |v| (v + 2) >> 2)
}

/// Whole coefficients over their steps, to the nearest whole number, halves away from 0.
#[inline(always)]
fn quantise(coefficients: &Block, inverse: &[[f32; SIDE]; SIDE]) -> Block {
    let mut out = [[0; SIDE]; SIDE];
    for (out, (c, inverse)) in out.iter_mut().zip(coefficients.iter().zip(inverse)) {
        for i in 0..SIDE {
            let size = c[i].abs() >> 3;
            // (a quotient is a half or at least 1/510 off one: far more than the product errs)
            let level = effectcraft_raster::whole(size as f32 * inverse[i] + 0.5005) as i32;
            out[i] = if c[i] < 0 { -level } else { level };
        }
    }
    out
}

struct Bits {
    out: Vec<u8>,
    /// The last bits, fewer than 32 between calls.
    acc: u64,
    n: u32,
}

impl Bits {
    /// The low `len` bits of `bits` (at most 32; those above are 0).
    #[inline(always)]
    fn put(&mut self, bits: u32, len: u32) {
        self.acc = self.acc << len | u64::from(bits);
        self.n += len;
        if self.n >= 32 {
            self.n -= 32;
            let word = ((self.acc >> self.n) as u32).to_be_bytes();
            self.acc &= (1 << self.n) - 1;
            if word.contains(&0xff) { self.stuffed(&word) } else { self.out.extend_from_slice(&word) }
        }
    }

    /// A byte of ones is followed by an empty one, or it would begin a marker.
    #[cold]
    fn stuffed(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.out.push(*b);
            if *b == 0xff {
                self.out.push(0);
            }
        }
    }

    #[inline(always)]
    fn code(&mut self, c: Code) {
        self.put(c.bits, c.len);
    }

    /// The code of `value`'s size, after `run` zeros, and its bits.
    #[inline(always)]
    fn value(&mut self, codes: &[Code; 256], run: u32, value: i32) {
        let size = 32 - value.unsigned_abs().leading_zeros();
        let low = (value + (value >> 31)) as u32 & ((1 << size) - 1);
        let c = codes[(run << 4 | size) as usize & 255];
        self.put(c.bits << size | low, c.len + size);
    }

    fn dc(&mut self, t: &ComponentTables, difference: i32) {
        self.value(&t.dc, 0, difference);
    }

    /// The other coefficients of a block. Whether all are 0.
    fn ac(&mut self, t: &ComponentTables, levels: &Block) -> bool {
        let levels = levels.as_flattened();
        let mut coded = 0u64;
        for (i, place) in ZIGZAG.iter().enumerate().skip(1) {
            coded |= u64::from(levels[usize::from(*place)] != 0) << i;
        }
        let (mut left, mut next) = (coded, 1);
        while left != 0 {
            let i = left.trailing_zeros();
            left &= left - 1;
            let mut run = i - next;
            while run > 15 {
                self.code(t.ac[0xf0]);
                run -= 16;
            }
            self.value(&t.ac, run, levels[usize::from(ZIGZAG[i as usize])]);
            next = i + 1;
        }
        if next < 64 {
            self.code(t.ac[0]);
        }
        coded == 0
    }

    /// The bytes, the last filled up with ones.
    fn finish(mut self) -> Vec<u8> {
        let fill = self.n.next_multiple_of(8) - self.n;
        let last = ((self.acc << fill) as u32 | ((1 << fill) - 1)).to_be_bytes();
        self.stuffed(&last[4 - (self.n + fill) as usize / 8..]);
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(file: impl Write, px: &[u8], w: u32, h: u32, quality: u8) -> Result<(), ImageError> {
        Encoder::new(w, h, quality)?.write(file, px)
    }

    #[test]
    fn sequence_tables_are_shared_but_scan_state_starts_fresh() {
        let encoder = Encoder::new(33, 19, 95).unwrap();
        assert!(encoder.header.is_some(), "unexpected JPEG table layout");
        let mut first = vec![];
        let mut last = vec![];
        let pixels = [217; 33 * 19 * 4];
        encoder.write(&mut first, &pixels).unwrap();
        encoder.write(Vec::new(), &[0; 33 * 19 * 4]).unwrap();
        assert!(encoder.write(Vec::new(), &pixels[1..]).is_err());
        encoder.write(&mut last, &pixels).unwrap();
        assert!(first == last);
        let decoded = image::load_from_memory(&last).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (33, 19));
    }

    /// Every file is the one the `image` crate writes.
    #[test]
    fn files_are_those_of_the_image_crate() {
        let mut seed = 3u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for (w, h) in [(1u32, 1u32), (8, 8), (7, 19), (64, 40), (130, 33)] {
            for kind in 0..6 {
                let mut px = Vec::new();
                for i in 0..w * h {
                    let (x, y) = (i % w, i / w);
                    let edge = (x + 2 * y) % 48 < 24;
                    px.extend(match kind {
                        0 => noise().to_le_bytes(),
                        // black and white, the largest coefficients
                        1 => [if noise().is_multiple_of(2) { 0 } else { 255 }; 4],
                        2 => [(x * 3) as u8, (y * 5) as u8, (x + y) as u8, 255],
                        // areas of one colour
                        3 => {
                            if edge {
                                [32, 40, 56, 255]
                            } else {
                                [240, 234, 216, 255]
                            }
                        }
                        4 => [(x / 16 * 90) as u8, (y / 16 * 70) as u8, 200, 255],
                        _ => [(noise() % 6) as u8 + 100, 120, (noise() % 3) as u8, 255],
                    });
                }
                let rgb: Vec<u8> = px.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                for quality in [1, 10, 49, 50, 75, 92, 100] {
                    let (mut ours, mut theirs) = (Vec::new(), Vec::new());
                    write(&mut ours, &px, w, h, quality).unwrap();
                    JpegEncoder::new_with_quality(&mut theirs, quality).encode(&rgb, w, h, ExtendedColorType::Rgb8).unwrap();
                    assert!(ours == theirs, "{w}x{h}, picture {kind}, quality {quality}");
                }
            }
        }
    }

    #[test]
    fn restarted_bands_decode_like_one_continuous_scan() {
        let (w, h) = (1025, 1131);
        let px: Vec<_> = (0..w * h).map(|i| [(i / w) as u8, (i % w) as u8, (i / 17) as u8, 255]).collect();
        let (mut single, tables) = Tables::new((w as u16, h as u16), 86).unwrap();
        single.extend(tables.scan(&px, w));
        single.extend([0xff, 0xd9]);
        let mut restarted = Vec::new();
        write(&mut restarted, px.as_flattened(), w as u32, h as u32, 86).unwrap();
        assert!(restarted.windows(2).filter(|m| *m == [0xff, 0xd0]).count() > 1, "exercise restart wraparound");
        let decode = |data: &[u8]| image::load_from_memory(data).unwrap().to_rgb8();
        assert!(decode(&restarted) == decode(&single));
    }

    /// The short way to divide rounds as `f32::round` does, for all coefficients and steps.
    #[test]
    fn levels_round_halves_away_from_zero() {
        for step in 1..=255u8 {
            let inverse = [[1.0 / f32::from(step); SIDE]; SIDE];
            for size in 0..=2_100 {
                let level = quantise(&[[-8 * size - 7; SIDE]; SIDE], &inverse)[0][0];
                assert_eq!(level, -(size as f32 / f32::from(step)).round() as i32, "{size} / {step}");
            }
        }
    }

    #[test]
    fn sizes_a_jpeg_cannot_have_are_errors() {
        assert!(write(Vec::new(), &[], 0, 4, 90).is_err());
        assert!(write(Vec::new(), &vec![0; 65_536 * 4], 65_536, 1, 90).is_err());
    }
}
