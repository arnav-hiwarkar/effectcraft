//! Exact rewrites of the CPU sink suffix only. Classes are local to one
//! immutable window, composite and codec. No identity survives a batch.

use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{MAX_OUTPUT_SIDE, OutputModule};
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420, yuv420_row_pair};
use effectcraft_raster::{Image, dither_u8, whole};
use rayon::prelude::*;

use crate::encode::{Input, Pixels};
use crate::lattice::{Candidate, Price, cheapest};

type Size = (u32, u32);

// Count all operator occurrences, including shared prefixes. The current
// rules generate at most 19. Never extract a partially explored class.
const OP_BUDGET: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Opaque,
    Crop,
    Over8,
    Fit,
    Pack420,
    Window8,
    OverPairs,
    WindowPairs,
}

/// Store complete unary terms. Every member of a class has the same result
/// type and coordinates. A failed insertion abandons the entire extraction.
#[derive(Default)]
struct Class {
    terms: Vec<Vec<Op>>,
}

impl Class {
    fn insert(&mut self, term: Vec<Op>, fuel: &mut usize) -> Option<()> {
        if !self.terms.contains(&term) {
            *fuel = fuel.checked_sub(term.len())?;
            self.terms.push(term);
        }
        Some(())
    }

    fn saturate(&mut self, window: &Window, fuel: &mut usize) -> Option<()> {
        use Op::{Crop, Fit, Opaque, Over8, OverPairs, Pack420, Window8, WindowPairs};
        let mut next = 0;
        while let Some(term) = self.terms.get(next) {
            next += 1;
            // Fit only clips the bottom/right and supplies black after Over8.
            // It cannot be moved before the composite as transparent extension.
            let replacement = match term.as_slice() {
                [Opaque, Crop, Over8, Fit] => vec![Opaque, Window8],
                [Opaque, Crop, Over8, Fit, Pack420] if window.pairs() && window.visible == window.coded => vec![Opaque, Crop, OverPairs],
                [Opaque, Window8, Pack420] if window.pairs() => vec![Opaque, WindowPairs],
                _ => continue,
            };
            self.insert(replacement, fuel)?;
        }
        Some(())
    }
}

struct Window {
    source: Size,
    visible: Size,
    coded: Size,
    left: i32,
    top: i32,
    cropped: bool,
    to: Yuv420,
    dither: bool,
}

impl Window {
    fn pairs(&self) -> bool {
        self.coded.0.is_multiple_of(2) && self.coded.1.is_multiple_of(2)
    }

    fn extract(&self, mut fuel: usize) -> Option<Kernel> {
        use Op::{Crop, Fit, Opaque, Over8, Pack420, Window8, WindowPairs};
        let mut bytes = Class::default();
        bytes.insert(vec![Opaque, Crop, Over8, Fit], &mut fuel)?;
        bytes.saturate(self, &mut fuel)?;
        // Lift every equivalent byte producer through the *same* pack. A
        // locally cheap producer need not admit the best fused consumer.
        let mut planes = Class::default();
        for mut term in bytes.terms {
            term.push(Pack420);
            planes.insert(term, &mut fuel)?;
        }
        planes.saturate(self, &mut fuel)?;
        let candidates = planes.terms.iter().filter_map(|term| {
            let kernel = match term.as_slice() {
                [Opaque, Window8, Pack420] => Kernel::Bytes,
                [Opaque, WindowPairs] => Kernel::Pairs,
                [Opaque, Crop, Over8, Fit, Pack420] | [Opaque, Crop, Op::OverPairs] => Kernel::Original,
                _ => return None,
            };
            Some(Candidate { certificate: Some(kernel), price: self.price(term), confidence: u8::from(matches!(kernel, Kernel::Original)) })
        });
        let limit = Price { work: u64::MAX, scratch_bytes: u64::MAX, output_bits: u64::MAX, distortion: 0 };
        cheapest(limit, candidates)
    }

    /// Logical full-image reads and writes plus one page-equivalent per
    /// traversal. Local row scratch is charged as storage, not frame traffic.
    fn price(&self, term: &[Op]) -> Price {
        let area = |(w, h): Size| u64::from(w) * u64::from(h);
        let p = area(self.visible);
        let (w, h) = self.coded;
        let q = area(self.coded);
        let kept = area((w.min(self.visible.0), h.min(self.visible.1)));
        let samples = q + 2 * area((w.div_ceil(2), h.div_ceil(2)));
        let out = samples * if self.to.codes == Codes420::Ten { 2 } else { 1 };
        let mut price = Price { work: 0, scratch_bytes: 0, output_bits: out * 8, distortion: 0 };
        for op in term {
            let (traffic, storage) = match op {
                Op::Opaque => continue,
                Op::Crop if !self.cropped => continue,
                Op::Crop => (32 * p, 16 * p),
                Op::Over8 => (20 * p, 4 * p),
                Op::Fit if self.visible == self.coded => continue,
                Op::Fit => (4 * (kept + q), 4 * q),
                Op::Pack420 => (4 * q + out, 0),
                Op::OverPairs => (16 * p + out, 1024),
                Op::Window8 => (16 * kept + 4 * q, 4 * q),
                Op::WindowPairs => (16 * kept + out, 8 * u64::from(w)),
            };
            price.work += traffic + 4096;
            price.scratch_bytes += storage;
        }
        price
    }
}

#[derive(Clone, Copy)]
enum Kernel {
    Original,
    Bytes,
    Pairs,
}

pub(crate) struct Program {
    window: Window,
    kernel: Kernel,
}

impl Program {
    /// Called only for the settled CPU RGB sink. Refuse unknown geometry
    /// producers and precision boundaries before building any equivalences.
    pub(crate) fn compile(input: Input, depth: BitDepth, om: &OutputModule, scale: f64, source: Size, coded: Size) -> Option<Self> {
        let Input::Yuv420(to) = input else { return None };
        let dither = depth != BitDepth::Bpc8;
        if om.resize.enabled || to.codes == Codes420::EightMean || (to.codes == Codes420::Ten && dither) {
            return None;
        }
        let (w, h) = source;
        if [w, h, coded.0, coded.1].iter().any(|&v| v == 0 || v > MAX_OUTPUT_SIDE as u32) {
            return None;
        }
        let visible = om.frame_size(w, h, scale);
        let (top, left, bottom, right) = om.crop.edges(w, h, scale);
        let cropped = (top, left, bottom, right) != (0, 0, 0, 0);
        if !cropped && visible == coded {
            return None;
        }
        let window = Window { source, visible, coded, left, top, cropped, to, dither };
        let kernel = window.extract(OP_BUDGET)?;
        (!matches!(kernel, Kernel::Original)).then_some(Self { window, kernel })
    }

    pub(crate) fn run(&self, img: &Image, bg: [f32; 3]) -> Option<Pixels> {
        let window = &self.window;
        if (img.width, img.height) != window.source || (img.width as usize).checked_mul(img.height as usize)? != img.data.len() {
            return None;
        }
        let (w, h) = (window.coded.0 as usize, window.coded.1 as usize);
        let frame = match self.kernel {
            Kernel::Original => return None,
            Kernel::Bytes => {
                let mut bytes = vec![0; 4 * w * h];
                bytes.par_chunks_mut(4 * w).enumerate().for_each(|(y, row)| window.row(img, bg, y, row));
                window.to.convert(&bytes, w, h)
            }
            Kernel::Pairs => match window.to.codes {
                Codes420::Eight => Frame420::Bits8(window.pack(img, bg, |v| whole(v + 0.5) as u8)),
                Codes420::Ten => Frame420::Bits10(window.pack(img, bg, |v| whole(4.0 * v + 0.5) as u16)),
                Codes420::EightMean => return None,
            },
        };
        Some(Pixels::Yuv420(window.to, frame))
    }
}

impl Window {
    fn row(&self, img: &Image, bg: [f32; 3], y: usize, dst: &mut [u8]) {
        // Clear codec padding even when reusing row scratch.
        if y >= self.visible.1 as usize {
            dst.fill(0);
            return;
        }
        let n = dst.len().min(4 * self.visible.0 as usize);
        let (pixels, padding) = dst.split_at_mut(n);
        padding.fill(0);
        let sy = y as i64 + i64::from(self.top);
        let left = i64::from(self.left);
        let len = n / 4;
        let write = |(x, (out, p)): (usize, (&mut [u8; 4], [f32; 4]))| {
            let k = 1.0 - p[3].clamp(0.0, 1.0);
            for c in 0..3 {
                let v = p[c] + bg[c] * k;
                // Saturating cast maps NaN to zero as in Pack::Over.
                out[c] = if self.dither { dither_u8(v, x as u32, y as u32) } else { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 };
            }
            out[3] = 255;
        };
        let dst = pixels.as_chunks_mut::<4>().0.iter_mut();
        if left >= 0 && left + len as i64 <= i64::from(img.width) && (0..i64::from(img.height)).contains(&sy) {
            let start = img.idx(left as u32, sy as u32);
            dst.zip(img.data[start..start + len].iter().copied()).enumerate().for_each(write);
        } else {
            // Outside the source but inside the crop, composite transparent black.
            dst.zip((0..len).map(|x| img.get(left + x as i64, sy))).enumerate().for_each(write);
        }
    }

    fn pack<T: Default + Copy + Send>(&self, img: &Image, bg: [f32; 3], quantize: impl Fn(f32) -> T + Sync) -> Planes<T> {
        let w = self.coded.0 as usize;
        let n = w * self.coded.1 as usize;
        let mut p = Planes { y: vec![T::default(); n], u: vec![T::default(); n / 4], v: vec![T::default(); n / 4] };
        let rows = p.y.par_chunks_mut(2 * w).zip(p.u.par_chunks_mut(w / 2)).zip(p.v.par_chunks_mut(w / 2));
        rows.enumerate().for_each_init(
            || vec![0; 8 * w],
            |rgba, (cy, ((ys, us), vs))| {
                for (dy, row) in rgba.chunks_exact_mut(4 * w).enumerate() {
                    self.row(img, bg, 2 * cy + dy, row);
                }
                yuv420_row_pair(rgba, ys, us, vs, &quantize);
            },
        );
        p
    }
}
