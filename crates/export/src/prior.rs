//! Damage origins suggest a translation. Reuse requires equal complete RGBA
//! cells or an exact conversion match at the same position in the last picture.

mod sparse;

use std::borrow::Cow;
use std::sync::{Arc, Weak};

use effectcraft_raster::yuv::{Codes420, Frame420, Planes};
use effectcraft_render::color::PxRect;

use crate::encode::Pixels;
use crate::pipeline::Picture;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Edges,
    Sparse,
}

#[derive(Default)]
pub(crate) struct Probe {
    mode: Option<Mode>,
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
    tiles: Option<sparse::Plan>,
}

/// Called only after checking alignment, source length and all three plane
/// bounds. A small draw can have no effect after flattening or quantization.
/// Use the same pair kernel as an ordinary patch. Clone on the first changed
/// code, then finish directly in that copy without converting any pair twice.
pub(crate) fn patch_small_avc(picture: &mut Arc<Pixels>, part: &[u8], rect: PxRect, w: u32) -> bool {
    let Pixels::Yuv420(to, frame) = picture.as_ref() else { return false };
    let width = (rect.x1 - rect.x0) as usize;
    let mut out = Cow::Borrowed(frame);
    let applied = if width <= 256 && part.len() <= 64 * 1024 {
        sparse::apply_eight(&mut out, part, rect, w, &mut [0; 3 * 256], true)
    } else {
        // Conservative damage can span a whole scanline. Bound the serial
        // probe to 24 KiB of scratch and at most 1/64 of a larger picture
        // beyond the small-patch budget. Leave changed bands to Rayon.
        let Frame420::Bits8(prev) = frame else { return false };
        if width > 8192 || part.len() > 512 * 1024 || (part.len() > 64 * 1024 && part.len() / 4 > prev.y.len() / 64) {
            return false;
        }
        let mut scratch = Vec::new();
        if scratch.try_reserve_exact(3 * width).is_err() {
            return false;
        }
        scratch.resize(3 * width, 0);
        sparse::apply_eight(&mut out, part, rect, w, &mut scratch, false)
    };
    if applied.is_none() {
        return false;
    }
    log::trace!(target: "effectcraft_export", "avc420 rect={rect:?} exclusive=false copied={}", matches!(out, Cow::Owned(_)));
    if let Cow::Owned(next) = out {
        *picture = Arc::new(Pixels::Yuv420(*to, next));
    }
    true
}

impl Previous {
    fn verify(self, picture: &Arc<Pixels>, part: &[u8], rect: PxRect, w: u32, k: u64, sparse: bool) -> Result<Edges, &'static str> {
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
        // Only stationary tiles can inherit the samples already at their destination.
        // A translated edge still needs a copy from the immutable source below.
        let tiles = if sparse && from == rect && top + bottom < height {
            let middle = PxRect { y0: rect.y0 + top, y1: rect.y1 - bottom, ..rect };
            let band = top as usize * (pair / 2)..part.len() - bottom as usize * (pair / 2);
            sparse::Plan::between(&self.part[band.clone()], &part[band], middle)
        } else {
            None
        };
        (top + bottom > 0 || tiles.is_some()).then_some(Edges { from, top, bottom, tiles }).ok_or("pixels")
    }
}

impl Probe {
    pub(crate) fn enabled(&mut self) -> bool {
        *self.mode.get_or_insert_with(|| match std::env::var("EFFECTCRAFT_PRIOR_PROBE").as_deref() {
            Ok("1") => Mode::Edges,
            Ok("sparse") => Mode::Sparse,
            _ => Mode::Off,
        }) != Mode::Off
    }

    pub(crate) fn patch(&mut self, picture: &Arc<Pixels>, part: Vec<u8>, rect: PxRect, (w, h): (u32, u32), k: u64) -> Option<Arc<Pixels>> {
        let previous = self.previous.take();
        let Pixels::Yuv420(to, frame) = picture.as_ref() else { return None };
        if !matches!((to.codes, frame), (Codes420::Eight | Codes420::EightMean, Frame420::Bits8(_)) | (Codes420::Ten, Frame420::Bits10(_))) {
            return None;
        }
        let width = rect.x1.checked_sub(rect.x0)?;
        let height = rect.y1.checked_sub(rect.y0)?;
        let stride = (width as usize).checked_mul(4)?;
        (w as usize).checked_mul(h as usize)?;
        if width == 0 || height == 0 || rect.x1 > w || rect.y1 > h || !frame.fits(w, h) || stride.checked_mul(height as usize)? != part.len() {
            return None;
        }
        let aligned = [rect.x0, rect.y0, width, height].iter().all(|n| n.is_multiple_of(2));
        let retain = aligned && part.capacity() <= 8 * 1024 * 1024;
        let edges = if aligned {
            previous.ok_or("cold").and_then(|p| p.verify(picture, &part, rect, w, k, self.mode == Some(Mode::Sparse)))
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
        let tiles = edges.as_ref().ok().and_then(|e| e.tiles.as_ref());
        let start = (middle.y0 - rect.y0) as usize * stride;
        let band = &part[start..][..rows as usize * stride];
        let out = if rows == 0 && !moved {
            Arc::clone(picture)
        } else if let Some(plan) = tiles {
            match plan.apply(*to, frame, band, middle, w)? {
                Cow::Borrowed(_) => Arc::clone(picture),
                Cow::Owned(next) => Arc::new(Pixels::Yuv420(*to, next)),
            }
        } else {
            // Misses and residual bands both go through the ordinary patcher,
            // including direct placement into the cloned picture for Eight.
            let mut next = if rows == 0 { Pixels::Yuv420(*to, frame.clone()) } else { picture.patched(band, middle, w)? };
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
        let band_px = u64::from(width) * u64::from(rows);
        let converted = tiles.map_or(band_px, |plan| plan.dirty_px);
        let tile_px = band_px - converted;
        let reused = u64::from(width) * u64::from(height - rows) + tile_px;
        let (still, translated) = if moved { (0, reused) } else { (reused, 0) };
        let result = if tiles.is_some() && Arc::ptr_eq(picture, &out) { "equal_planes" } else { edges.as_ref().err().copied().unwrap_or("verified") };
        log::debug!(target: "effectcraft_export",
            "prior420 rect={rect:?} result={result} still_px={still} translated_px={translated} converted_px={converted} retained={retain} tile_px={tile_px}");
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
    fn avc_patch_preserves_queued_frames_and_catches_the_last_cr_sample() {
        let to = Yuv420::default();
        let size = (261, 69);
        let rect = PxRect { x0: 4, y0: 4, x1: 260, y1: 68 };
        let mut probe = Probe { mode: Some(Mode::Off), previous: None };
        let rgba = vec![128; 261 * 69 * 4];
        let mut picture = Arc::new(Pixels::Yuv420(to, to.convert(&rgba, 261, 69)));
        let queued = Arc::clone(&picture);
        let wide = PxRect { x0: 2, y0: 2, x1: 260, y1: 4 };
        assert!(!picture.patch_avc(&[0; 258 * 8], wide, size, &mut probe));
        assert!(Arc::ptr_eq(&queued, &picture));
        let mut part = vec![128; 256 * 64 * 4];
        let end = part.len();
        part[end - 1] = 0; // Alpha does not enter the planar converter.
        assert!(picture.patch_avc(&part, rect, size, &mut probe));
        assert!(Arc::ptr_eq(&queued, &picture));
        part[end - 4..end - 1].copy_from_slice(&[135, 126, 128]);
        assert!(picture.patch_avc(&part, rect, size, &mut probe));
        assert!(!Arc::ptr_eq(&queued, &picture));
        let Pixels::Yuv420(_, Frame420::Bits8(old)) = queued.as_ref() else { panic!("expected queued planes") };
        let Pixels::Yuv420(_, Frame420::Bits8(new)) = picture.as_ref() else { panic!("expected current planes") };
        assert_eq!(old.y, new.y);
        assert_eq!(old.u, new.u);
        assert_ne!(old.v, new.v);
        assert_eq!(Frame420::Bits8(old.clone()), to.convert(&rgba, 261, 69));

        // A weak identity witness must never upgrade to the next picture.
        let witness = Arc::downgrade(&picture);
        part.fill(0);
        assert!(picture.patch_avc(&part, rect, size, &mut probe));
        assert!(witness.upgrade().is_none());
        let before = picture.planes(8, size.0, size.1).unwrap().into_owned();
        part.fill(255);
        let mut explicit = Probe { mode: Some(Mode::Sparse), previous: None };
        assert!(!picture.patch_avc(&part, rect, size, &mut explicit));
        assert!(!picture.patch_avc(&part[..end - 1], rect, size, &mut probe));
        assert!(!picture.patch_avc(&part, PxRect { x0: 3, ..rect }, size, &mut probe));
        assert!(!picture.patch_avc(&part, rect, (260, 69), &mut probe));
        assert_eq!(picture.planes(8, size.0, size.1).unwrap().as_ref(), &before);
    }

    #[test]
    fn wide_avc_damage_shares_equal_codes_and_rejects_a_final_chroma_change() {
        let to = Yuv420::default();
        let (w, h) = (3841, 1081);
        let mut probe = Probe { mode: Some(Mode::Off), previous: None };
        for rows in [2, 16] {
            let rect = PxRect { x0: 2, y0: 1080 - rows, x1: 3840, y1: 1080 };
            let mut rgba = vec![128; w * h * 4];
            let mut picture = Arc::new(Pixels::Yuv420(to, to.convert(&rgba, w, h)));
            let queued = Arc::clone(&picture);
            let mut part = vec![128; 3838 * rows as usize * 4];
            let end = part.len();
            part[end - 1] = 0;
            assert!(picture.patch_avc(&part, rect, (w as u32, h as u32), &mut probe));
            assert!(Arc::ptr_eq(&queued, &picture));
            part[end - 4..end - 1].copy_from_slice(&[135, 126, 128]);
            assert!(!picture.patch_avc(&part, rect, (w as u32, h as u32), &mut probe));
            assert!(Arc::ptr_eq(&queued, &picture));
            let Pixels::Yuv420(_, original) = queued.as_ref() else { unreachable!() };
            assert_eq!(original, &to.convert(&rgba, w, h));
            crate::pipeline::patch(&mut rgba, &part, rect, w as u32, 4);
            let Pixels::Yuv420(_, patched) = picture.patched(&part, rect, w as u32).unwrap() else { unreachable!() };
            assert_ne!(&patched, original);
            assert_eq!(patched, to.convert(&rgba, w, h));
        }
    }

    #[test]
    fn exclusive_and_shared_avc_damage_match_full_conversion_through_reordering() {
        use craft_video::h264::{Encoder, EncoderConfig, Packet, RateControl, YuvFrame};

        let (w, h) = (160, 96);
        let rect = PxRect { x0: 6, y0: 10, x1: 140, y1: 80 };
        let to = Yuv420::default();
        let mut probe = Probe { mode: Some(Mode::Off), previous: None };
        let mut rgba = vec![0; w * h * 4];
        let mut picture = Arc::new(Pixels::Yuv420(to, to.convert(&rgba, w, h)));
        let mut cfg = EncoderConfig::new(w as u32, h as u32, 25, 1);
        cfg.rate = RateControl::Vbr { target_kbps: 500, max_kbps: 750 };
        cfg.threads = 1;
        cfg.keyint = 5;
        let (mut patched, mut whole) = (Encoder::new(cfg.clone()).unwrap(), Encoder::new(cfg).unwrap());
        let submit = |encoder: &mut Encoder, frame: &Frame420, pts| {
            let Frame420::Bits8(p) = frame else { panic!("expected eight-bit input") };
            encoder.try_encode(&YuvFrame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: w / 2 }, pts).unwrap()
        };
        let packets = |ps: Vec<Packet>| ps.into_iter().map(|p| (p.pts, p.dts, p.keyframe, p.data)).collect::<Vec<_>>();
        for k in 0..9 {
            let part: Vec<u8> = (0..134 * 70 * 4).map(|i| (i * 73 + k * 31 + i / 7) as u8).collect();
            crate::pipeline::patch(&mut rgba, &part, rect, w as u32, 4);
            let expected = to.convert(&rgba, w, h);
            let pending = (k % 2 != 0).then(|| Arc::clone(&picture));
            let Pixels::Yuv420(_, Frame420::Bits8(old)) = picture.as_ref() else { panic!("expected input planes") };
            let addresses = (old.y.as_ptr(), old.u.as_ptr(), old.v.as_ptr());
            assert!(picture.patch_avc(&part, rect, (w as u32, h as u32), &mut probe));
            let Pixels::Yuv420(_, frame @ Frame420::Bits8(new)) = picture.as_ref() else { panic!("expected patched planes") };
            assert_eq!(addresses == (new.y.as_ptr(), new.u.as_ptr(), new.v.as_ptr()), pending.is_none());
            assert_eq!(frame, &expected);
            assert_eq!(packets(submit(&mut patched, frame, k)), packets(submit(&mut whole, &expected, k)));
        }
        assert_eq!(packets(patched.flush()), packets(whole.flush()));
    }

    #[test]
    fn sparse_sharing_requires_every_converted_sample_to_match() {
        // A nonzero origin, odd canvas stride and a final tile of just one chroma cell.
        let size = (261, 69);
        let rect = PxRect { x0: 2, y0: 2, x1: 260, y1: 68 };
        let part = vec![128; 258 * 66 * 4];
        let end = part.len();
        for codes in [Codes420::Eight, Codes420::EightMean, Codes420::Ten] {
            let to = Yuv420::from(codes);
            let blank = Arc::new(Pixels::Yuv420(to, to.convert(&vec![0; 261 * 69 * 4], 261, 69)));
            let mut probe = Probe { mode: Some(Mode::Sparse), previous: None };
            let first = blank.patch_frame(part.clone(), rect, size, 1, &mut probe).unwrap();
            let mut alpha = part.clone();
            alpha[3] ^= 1;
            alpha[end - 1] ^= 1;
            let shared = first.patch_frame(alpha, rect, size, 2, &mut probe).unwrap();
            assert!(Arc::ptr_eq(&first, &shared));

            // Keep both corners dirty. Relative to grey, the first RGB edit
            // changes only V and the second changes only a low ten-bit Y bit.
            let mut last = shared;
            for (k, rgb) in [(3, [135, 126, 128]), (4, [129, 128, 129]), (5, [128; 3]), (6, [0, 0, 255])] {
                let mut bytes = part.clone();
                bytes[3] ^= k as u8;
                if k == 6 {
                    // Clone on the first pair, then write the remaining rows and far tile.
                    bytes[0] = 255;
                    bytes[2 * 258 * 4 + 1] = 0;
                }
                bytes[end - 4..end - 1].copy_from_slice(&rgb);
                let expected = first.patched(&bytes, rect, size.0).unwrap();
                let out = last.patch_frame(bytes, rect, size, k, &mut probe).unwrap();
                let (Pixels::Yuv420(_, expected), Pixels::Yuv420(_, actual)) = (&expected, out.as_ref()) else { panic!("missing planes") };
                assert_eq!(actual, expected, "{codes:?} frame {k}");
                assert_eq!(Arc::ptr_eq(&last, &out), k == 5 && codes != Codes420::Ten);
                last = out;
            }
        }
    }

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
            let mut probe = Probe { mode: Some(Mode::Edges), previous: None };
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
