//! Consecutive CPU damage rectangles predict a translation (possibly zero).
//! Only equal, complete RGBA row pairs can reuse 4:2:0 input samples. These
//! are never codec references or evidence that a picture can be skipped.

use std::borrow::Cow;

use effectcraft_raster::yuv::{Frame420, Planes, Yuv420};
use effectcraft_render::color::PxRect;

/// One existing allocation from this batch. A whole draw resets the history.
/// The picture and converter are fixed across holds and partial draws.
#[derive(Default)]
pub(crate) struct Probe {
    enabled: Option<bool>,
    previous: Option<(PxRect, Vec<u8>)>,
}

/// Verified leading and trailing rows. The unverified middle remains contiguous
/// so the ordinary parallel converter needs at most one call.
struct Edges {
    from: PxRect,
    top: u32,
    bottom: u32,
}

fn verify(from: PxRect, old: &[u8], rect: PxRect, part: &[u8]) -> Result<Edges, &'static str> {
    let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
    if width != from.x1 - from.x0 || height != from.y1 - from.y0 || width == 0 || height == 0 {
        return Err("extent");
    }
    if [rect.x0, rect.y0, from.x0, from.y0, width, height].iter().any(|v| !v.is_multiple_of(2)) {
        return Err("chroma_alignment");
    }
    let pair = (width as usize).checked_mul(8).ok_or("stride")?;
    if pair.checked_mul(height as usize / 2) != Some(part.len()) || old.len() != part.len() {
        return Err("length");
    }
    let pairs = || old.chunks_exact(pair).zip(part.chunks_exact(pair));
    let top = pairs().take_while(|(a, b)| a == b).count() as u32 * 2;
    let bottom = if top == height { 0 } else { pairs().rev().take_while(|(a, b)| a == b).count() as u32 * 2 };
    (top + bottom > 0).then_some(Edges { from, top, bottom }).ok_or("pixels")
}

impl Probe {
    /// A borrowed result shares the entire previous input. Only a verified
    /// zero translation with no remaining rows permits this.
    pub(crate) fn patch<'a>(&mut self, to: Yuv420, frame: &'a Frame420, part: Vec<u8>, rect: PxRect, w: u32) -> Option<Cow<'a, Frame420>> {
        let enabled = *self.enabled.get_or_insert_with(|| std::env::var_os("EFFECTCRAFT_PRIOR_PROBE").as_deref() == Some(std::ffi::OsStr::new("1")));
        let retain = enabled && part.capacity() <= 8 * 1024 * 1024;
        let edges = self.previous.take().ok_or("cold").and_then(|(from, old)| verify(from, &old, rect, &part));
        let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        let mut middle = rect;
        if let Ok(e) = &edges {
            middle.y0 += e.top;
            middle.y1 -= e.bottom;
        }
        let rows = middle.y1 - middle.y0;
        let moved = edges.as_ref().is_ok_and(|e| e.from != rect);
        if enabled {
            let reused = u64::from(width) * u64::from(height - rows);
            let (still, translated) = if moved { (0, reused) } else { (reused, 0) };
            let result = edges.as_ref().err().copied().unwrap_or("verified");
            let converted = u64::from(width) * u64::from(rows);
            log::debug!(target: "effectcraft_export",
                "prior420 rect={rect:?} result={result} still_px={still} translated_px={translated} converted_px={converted} retained={retain}");
        }
        let new = if edges.is_err() {
            Some(to.convert(&part, width as usize, height as usize))
        } else if rows > 0 {
            let start = (middle.y0 - rect.y0) as usize * width as usize * 4;
            Some(to.convert(&part[start..][..rows as usize * width as usize * 4], width as usize, rows as usize))
        } else {
            None
        };
        if retain {
            self.previous = Some((rect, part));
        }
        if new.is_none() && !moved {
            return Some(Cow::Borrowed(frame));
        }
        let motion = edges.ok().filter(|_| moved);
        Some(Cow::Owned(match (frame, &new) {
            (Frame420::Bits8(old), Some(Frame420::Bits8(p))) => Frame420::Bits8(apply(old, Some(p), middle, motion, w)),
            (Frame420::Bits10(old), Some(Frame420::Bits10(p))) => Frame420::Bits10(apply(old, Some(p), middle, motion, w)),
            (Frame420::Bits8(old), None) => Frame420::Bits8(apply(old, None, middle, motion, w)),
            (Frame420::Bits10(old), None) => Frame420::Bits10(apply(old, None, middle, motion, w)),
            // No valid patch across depths. The negotiated converter made both.
            _ => return None,
        }))
    }
}

fn apply<T: Copy>(old: &Planes<T>, new: Option<&Planes<T>>, middle: PxRect, motion: Option<Edges>, w: u32) -> Planes<T> {
    let mut out = old.clone();
    if let Some(e) = motion {
        // Always read the immutable source, even when the translation overlaps.
        let copy = |src: &[T], dst: &mut [T], scale: u32| {
            let stride = w.div_ceil(scale) as usize;
            let width = ((middle.x1 - middle.x0) / scale) as usize;
            let height = (e.from.y1 - e.from.y0) / scale;
            let from = (e.from.y0 / scale) as usize * stride + (e.from.x0 / scale) as usize;
            let to = ((middle.y0 - e.top) / scale) as usize * stride + (middle.x0 / scale) as usize;
            for row in (0..e.top / scale).chain(height - e.bottom / scale..height) {
                let offset = row as usize * stride;
                dst[to + offset..][..width].copy_from_slice(&src[from + offset..][..width]);
            }
        };
        copy(&old.y, &mut out.y, 1);
        copy(&old.u, &mut out.u, 2);
        copy(&old.v, &mut out.v, 2);
    }
    if let Some(new) = new {
        let half = PxRect { x0: middle.x0 / 2, y0: middle.y0 / 2, x1: middle.x1.div_ceil(2), y1: middle.y1.div_ceil(2) };
        crate::pipeline::patch(&mut out.y, &new.y, middle, w, 1);
        crate::pipeline::patch(&mut out.u, &new.u, half, w.div_ceil(2), 1);
        crate::pipeline::patch(&mut out.v, &new.v, half, w.div_ceil(2), 1);
    }
    out
}
