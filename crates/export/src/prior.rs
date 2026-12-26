//! Damage origins suggest a translation. Only equal, complete RGBA row pairs
//! from the immediately preceding partial draw can authorize reuse of Y/U/V.

use std::sync::{Arc, Weak};

use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::color::PxRect;

use crate::encode::Pixels;
use crate::pipeline::Picture;

#[derive(Default)]
pub(crate) struct Probe {
    enabled: Option<bool>,
    previous: Option<Previous>,
}

/// The weak reference binds the packed bytes to the picture they actually
/// produced (including its converter) without keeping any planes alive.
struct Previous {
    picture: Weak<Pixels>,
    k: u64,
    w: u32,
    rect: PxRect,
    part: Vec<u8>,
}

struct Edges {
    from: PxRect,
    top: u32,
    bottom: u32,
}

impl Previous {
    fn verify(self, picture: &Arc<Pixels>, part: &[u8], rect: PxRect, w: u32, k: u64) -> Result<Edges, &'static str> {
        if self.k.checked_add(1) != Some(k) || self.w != w || !self.picture.upgrade().is_some_and(|old| Arc::ptr_eq(&old, picture)) {
            return Err("discontinuity");
        }
        let from = self.rect;
        let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        if width != from.x1 - from.x0 || height != from.y1 - from.y0 {
            return Err("extent");
        }
        // Both validated patches have exactly height / 2 complete pairs.
        let pair = width as usize * 8;
        let pairs = || self.part.chunks_exact(pair).zip(part.chunks_exact(pair));
        let top = pairs().take_while(|(a, b)| a == b).count() as u32 * 2;
        let bottom = if top == height { 0 } else { pairs().rev().take_while(|(a, b)| a == b).count() as u32 * 2 };
        (top + bottom > 0).then_some(Edges { from, top, bottom }).ok_or("pixels")
    }
}

impl Probe {
    pub(crate) fn enabled(&mut self) -> bool {
        *self.enabled.get_or_insert_with(|| std::env::var_os("EFFECTCRAFT_PRIOR_PROBE").as_deref() == Some(std::ffi::OsStr::new("1")))
    }

    pub(crate) fn patch(&mut self, picture: &Arc<Pixels>, part: Vec<u8>, rect: PxRect, (w, h): (u32, u32), k: u64) -> Option<Arc<Pixels>> {
        let previous = self.previous.take();
        let Pixels::Yuv420(to, frame) = picture.as_ref() else { return None };
        let width = rect.x1.checked_sub(rect.x0)?;
        let height = rect.y1.checked_sub(rect.y0)?;
        let stride = (width as usize).checked_mul(4)?;
        if width == 0 || height == 0 || rect.x1 > w || rect.y1 > h || !frame.fits(w, h) || stride.checked_mul(height as usize)? != part.len() {
            return None;
        }
        let aligned = [rect.x0, rect.y0, width, height].iter().all(|n| n.is_multiple_of(2));
        let retain = aligned && part.capacity() <= 8 * 1024 * 1024;
        let edges = if aligned {
            previous.ok_or("cold").and_then(|p| p.verify(picture, &part, rect, w, k))
        } else {
            drop(previous);
            Err("chroma_alignment")
        };
        let mut middle = rect;
        if let Ok(e) = &edges {
            middle.y0 += e.top;
            middle.y1 -= e.bottom;
        }
        let rows = middle.y1 - middle.y0;
        let moved = edges.as_ref().is_ok_and(|e| e.from != rect);
        let out = if rows == 0 && !moved {
            Arc::clone(picture)
        } else {
            // Misses and residual bands both go through the ordinary patcher,
            // including direct placement into the cloned picture for Eight.
            let mut next = if rows == 0 {
                Pixels::Yuv420(*to, frame.clone())
            } else {
                let start = (middle.y0 - rect.y0) as usize * stride;
                picture.patched(&part[start..][..rows as usize * stride], middle, w)?
            };
            if let Ok(e) = &edges
                && moved
            {
                let Pixels::Yuv420(_, dst) = &mut next else { return None };
                match (frame, dst) {
                    (Frame420::Bits8(old), Frame420::Bits8(out)) => e.copy(old, out, rect, w),
                    (Frame420::Bits10(old), Frame420::Bits10(out)) => e.copy(old, out, rect, w),
                    _ => return None,
                }
            }
            Arc::new(next)
        };
        if retain {
            self.previous = Some(Previous { picture: Arc::downgrade(&out), k, w, rect, part });
        }
        let reused = u64::from(width) * u64::from(height - rows);
        let (still, translated) = if moved { (0, reused) } else { (reused, 0) };
        let result = edges.as_ref().err().copied().unwrap_or("verified");
        let converted = u64::from(width) * u64::from(rows);
        log::debug!(target: "effectcraft_export",
            "prior420 rect={rect:?} result={result} still_px={still} translated_px={translated} converted_px={converted} retained={retain}");
        Some(out)
    }
}

impl Edges {
    fn copy<T: Copy>(&self, old: &Planes<T>, out: &mut Planes<T>, rect: PxRect, w: u32) {
        // Read immutable planes even if the middle or other edge overwrote
        // part of the source rectangle in the destination.
        let copy = |src: &[T], dst: &mut [T], scale: u32| {
            let stride = w.div_ceil(scale) as usize;
            let width = ((rect.x1 - rect.x0) / scale) as usize;
            let height = (rect.y1 - rect.y0) / scale;
            let start = |r: PxRect| (r.y0 / scale) as usize * stride + (r.x0 / scale) as usize;
            let (from, to) = (start(self.from), start(rect));
            for row in (0..self.top / scale).chain(height - self.bottom / scale..height) {
                let offset = row as usize * stride;
                dst[to + offset..][..width].copy_from_slice(&src[from + offset..][..width]);
            }
        };
        copy(&old.y, &mut out.y, 1);
        copy(&old.u, &mut out.u, 2);
        copy(&old.v, &mut out.v, 2);
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_raster::yuv::{Codes420, Yuv420};

    use super::*;

    #[test]
    fn patch_reuse_is_bound_to_the_previous_output_and_frame() {
        let size = (11, 9);
        let a = PxRect { x0: 0, y0: 0, x1: 6, y1: 6 };
        let b = PxRect { x0: 2, y0: 2, x1: 8, y1: 8 };
        let part: Vec<u8> = (0..6 * 6 * 4).map(|i| (i * 37) as u8).collect();
        let mut changed = part.clone();
        changed[3 * 6 * 4 + 1] ^= 255;
        for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
            let to = Yuv420::from(codes);
            let blank = Arc::new(Pixels::Yuv420(to, to.convert(&[0; 11 * 9 * 4], 11, 9)));
            let mut probe = Probe { enabled: Some(true), previous: None };
            let first = blank.patch_frame(part.clone(), a, size, 1, &mut probe).unwrap();
            let still = first.patch_frame(part.clone(), a, size, 2, &mut probe).unwrap();
            assert!(Arc::ptr_eq(&first, &still));
            let gap = still.patch_frame(part.clone(), a, size, 4, &mut probe).unwrap();
            assert!(!Arc::ptr_eq(&still, &gap));

            // The index follows, but the source picture has been replaced.
            // Stale evidence would copy blank samples instead of the patch.
            let mut last = blank;
            for (k, rect, bytes) in [(5, b, &part), (6, a, &changed), (7, b, &changed)] {
                let expected = last.patched(bytes, rect, size.0).unwrap();
                let out = last.patch_frame(bytes.clone(), rect, size, k, &mut probe).unwrap();
                let (Pixels::Yuv420(_, expected), Pixels::Yuv420(_, actual)) = (&expected, out.as_ref()) else { panic!("missing planes") };
                assert_eq!(actual, expected, "{codes:?} frame {k}");
                last = out;
            }
        }
    }
}
