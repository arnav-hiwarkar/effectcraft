//! Adjacent-frame experiment. Both inputs share geometry, packing and background.
//! Only the previous float image and its independently converted bytes are cached.
use super::{Colour, Format, Image, POISON, Plane, Surface};
use crate::yuv::same_float_pair;
use rayon::prelude::*;
use std::{hint::black_box, time::Instant};

const STRIP: usize = 128;
const BG: [f32; 3] = [0.19, 0.7, 0.37];

#[derive(Clone, Copy, Debug)]
enum Mode {
    Nv12,
    Deep10,
    Byte10,
}

impl Mode {
    fn bytes(self) -> usize {
        if matches!(self, Self::Nv12) { 1 } else { 2 }
    }

    fn write(self, img: &Image, y: Plane<'_>, uv: Plane<'_>) {
        let format = if matches!(self, Self::Nv12) { Format::Nv12 { dither: false } } else { Format::P010Le };
        let mut dst = Surface { format, colour: Colour::BT709_LIMITED, width: img.width, height: img.height, y, uv };
        match self {
            Self::Byte10 => dst.write_over_rgb8(img, BG),
            _ => dst.write_over(img, BG),
        }
        .unwrap();
    }
}

struct Output {
    y: Vec<u8>,
    uv: Vec<u8>,
    ys: usize,
    us: usize,
}

impl Output {
    fn new(img: &Image, mode: Mode, sentinel: u8) -> Self {
        let (w, h) = (img.width as usize, img.height as usize);
        let (ys, us) = ((w + 3) * mode.bytes(), (w + 7) * mode.bytes());
        Self { y: vec![sentinel; ys * h], uv: vec![sentinel; us * (h / 2)], ys, us }
    }

    fn full(&mut self, img: &Image, mode: Mode) {
        mode.write(img, Plane { bytes: &mut self.y, stride: self.ys }, Plane { bytes: &mut self.uv, stride: self.us });
    }

    // Return the number of pixels reused. Coalesce consecutive misses into
    // one real conversion and borrow only the visible extent of each output.
    fn reuse(&mut self, prev: &Image, packed: &Self, next: &Image, mode: Mode) -> usize {
        let (w, n) = (next.width as usize, mode.bytes());
        let (ys, us) = (self.ys, self.us);
        let pairs = self.y.par_chunks_exact_mut(2 * ys).zip(self.uv.par_chunks_exact_mut(us));
        pairs
            .enumerate()
            .map_init(Image::default, |scratch, (i, (y, uv))| {
                let offset = 2 * w * i;
                let old = &prev.data[offset..offset + 2 * w];
                let new = &next.data[offset..offset + 2 * w];
                let mut dirty_start = 0;
                let mut hits = 0;
                for x in (0..w).step_by(STRIP).chain([w]) {
                    let end = (x + STRIP).min(w);
                    if x < w && !(same_float_pair(&old[x..end], &new[x..end]) && same_float_pair(&old[w + x..w + end], &new[w + x..w + end])) {
                        continue;
                    }
                    if dirty_start < x {
                        scratch.width = (x - dirty_start) as u32;
                        scratch.height = 2;
                        scratch.data.clear();
                        scratch.data.extend_from_slice(&new[dirty_start..x]);
                        scratch.data.extend_from_slice(&new[w + dirty_start..w + x]);
                        mode.write(
                            scratch,
                            Plane { bytes: &mut y[dirty_start * n..ys + x * n], stride: ys },
                            Plane { bytes: &mut uv[dirty_start * n..x * n], stride: us },
                        );
                    }
                    if x == w {
                        break;
                    }
                    for row in [0, ys] {
                        let a = row + x * n;
                        let b = row + end * n;
                        y[a..b].copy_from_slice(&packed.y[2 * i * ys + a..2 * i * ys + b]);
                    }
                    uv[x * n..end * n].copy_from_slice(&packed.uv[i * us + x * n..i * us + end * n]);
                    hits += 2 * (end - x);
                    dirty_start = end;
                }
                hits
            })
            .sum()
    }
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Duplicate,
    Interior,
    Rows,
    Full,
}

fn exercise(w: usize, h: usize, measure: bool) {
    assert!(w > STRIP && w.is_multiple_of(2) && h >= 6 && h.is_multiple_of(2));
    let mut prev = Image::new(w as u32, h as u32);
    for (i, p) in prev.data.iter_mut().enumerate() {
        let noise = |seed| crate::hash_noise((i % w) as u32, (i / w) as u32, seed);
        let a = noise(3);
        *p = [a * noise(0), a * noise(1), a * noise(2), a];
    }
    for mode in [Mode::Nv12, Mode::Deep10, Mode::Byte10] {
        let mut packed = Output::new(&prev, mode, !POISON);
        packed.full(&prev, mode);
        let mut reference = Output::new(&prev, mode, POISON);
        let mut candidate = Output::new(&prev, mode, POISON);
        for change in [Change::Duplicate, Change::Interior, Change::Rows, Change::Full] {
            let mut next = prev.clone();
            let changed = match change {
                Change::Duplicate => 0,
                Change::Interior => {
                    // No endpoints change in the first strip. The bottom-right
                    // pixel exercises a clipped strip and the very last UV pair.
                    next.data[w + 37][3] = 1.0;
                    next.data[w * h - 1] = [0.0, 0.0, 1.0, 1.0];
                    2 * (STRIP + (w - 1) % STRIP + 1)
                }
                Change::Rows => {
                    // Change one row in every fourth pair. Its partner still
                    // contributes to chroma and must be available to the writer.
                    let rows = (2..h).step_by(8);
                    let pixels = rows.len() * 2 * w;
                    for row in rows {
                        next.data[row * w..(row + 1) * w].fill([0.1, 0.2, 0.3, 0.5]);
                    }
                    pixels
                }
                Change::Full => {
                    for p in &mut next.data {
                        *p = [p[2], p[0], p[1], 1.0];
                    }
                    w * h
                }
            };
            let mut ratios = Vec::new();
            let mut times = [Vec::new(), Vec::new()];
            for trial in 0..if measure { 8 } else { 1 } {
                for out in [&mut reference, &mut candidate] {
                    out.y.fill(POISON);
                    out.uv.fill(POISON);
                }
                let mut hits = 0;
                let mut elapsed = [0.0; 2];
                for which in [trial % 2, 1 - trial % 2] {
                    let start = Instant::now();
                    if which == 0 {
                        reference.full(black_box(&next), mode);
                    } else {
                        hits = candidate.reuse(black_box(&prev), black_box(&packed), black_box(&next), mode);
                    }
                    elapsed[which] = start.elapsed().as_secs_f64();
                }
                assert_eq!(hits, w * h - changed, "{mode:?} {change:?}");
                for (got, want, pitch) in [(&candidate.y, &reference.y, candidate.ys), (&candidate.uv, &reference.uv, candidate.us)] {
                    assert!(got == want, "{w}x{h} {mode:?} {change:?} pitch={pitch}");
                    assert!(got.chunks_exact(pitch).all(|row| row[w * mode.bytes()..].iter().all(|&b| b == POISON)));
                }
                if trial > 0 {
                    ratios.push(elapsed[0] / elapsed[1]);
                    for (v, sample) in times.iter_mut().zip(elapsed) {
                        v.push(sample * 1000.0);
                    }
                }
            }
            if measure {
                ratios.sort_by(f64::total_cmp);
                for v in &mut times {
                    v.sort_by(f64::total_cmp);
                }
                println!(
                    "strip {w}x{h} {mode:?} {change:?} converted={changed} full_ms={:.3} reuse_ms={:.3} paired={:.3} range={:.3}..{:.3}",
                    times[0][3], times[1][3], ratios[3], ratios[0], ratios[6]
                );
            }
        }
    }
}

#[test]
fn adjacent_frames_match_full_surface_including_padding() {
    for width in [130, 256, 390] {
        exercise(width, 12, false);
    }
    if std::env::var_os("EFFECTCRAFT_STRIP_BENCH").is_some() {
        exercise(1918, 1080, true);
        exercise(3840, 2160, true);
    }
}
