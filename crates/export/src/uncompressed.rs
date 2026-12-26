//! Uncompressed QuickTime video (`raw `): 8-bit RGB ("Millions of Colors", depth 24) or ARGB
//! ("Millions of Colors+", depth 32), one frame per sample, muxed by FilmCraft's QuickTime writer
//! next to PCM audio like ProRes.
//!
//! Layout from the QuickTime File Format specification (Apple, "Video Sample Description" and
//! "Uncompressed RGB" formats): pixels are stored top to bottom, components big-endian in
//! A R G B / R G B order, and each row is padded to an even number of bytes (only depth 24 at odd
//! widths needs it).

use std::sync::Arc;

use craft_media::isobmff::{CodecConfig, FourCc, SampleEntry, VideoParams};
use rayon::prelude::*;

use crate::encode::{Input, Packet, Pixels, VideoEncoder};
use crate::{ExportError, Result};

pub(crate) struct Raw {
    w: u32,
    h: u32,
    alpha: bool,
}

/// Skip clear margins both in place and in a freshly zeroed destination.
/// Inspect all four channels. Straight RGB can survive zero alpha.
fn argb_span(row: &[[u8; 4]]) -> std::ops::Range<usize> {
    const CLEAR: [[u8; 4]; 16] = [[0; 4]; 16];
    let (blocks, tail) = row.as_chunks::<16>();
    let first = blocks.iter().position(|b| b != &CLEAR).unwrap_or(blocks.len());
    let start = first * 16;
    if tail.iter().any(|p| *p != [0; 4]) {
        return start..row.len();
    }
    if first == blocks.len() {
        return 0..0;
    }
    let skip = blocks[first + 1..].iter().rev().take_while(|b| **b == CLEAR).count();
    start..(blocks.len() - skip) * 16
}

impl Raw {
    /// `alpha`: write ARGB (depth 32); otherwise RGB (depth 24).
    pub(crate) fn new(w: u32, h: u32, alpha: bool) -> Result<Raw> {
        if w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
            return Err(ExportError::Unsupported(format!("uncompressed QuickTime frames must be 1–65535 px, not {w}×{h}")));
        }
        Ok(Raw { w, h, alpha })
    }

    fn depth(&self) -> u16 {
        if self.alpha { 32 } else { 24 }
    }

    /// Bytes per stored row (even).
    fn row_bytes(&self) -> usize {
        let n = self.w as usize * if self.alpha { 4 } else { 3 };
        n + (n & 1)
    }

    /// The `raw ` video sample description payload (after the 8-byte box header).
    fn description(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(78);
        b.extend_from_slice(&[0; 6]); // reserved
        b.extend_from_slice(&1u16.to_be_bytes()); // data reference index
        b.extend_from_slice(&[0; 4]); // version, revision level
        b.extend_from_slice(&[0; 4]); // vendor
        b.extend_from_slice(&0u32.to_be_bytes()); // temporal quality
        b.extend_from_slice(&1024u32.to_be_bytes()); // spatial quality: codecLosslessQuality
        b.extend_from_slice(&(self.w as u16).to_be_bytes());
        b.extend_from_slice(&(self.h as u16).to_be_bytes());
        b.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
        b.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes()); // data size
        b.extend_from_slice(&1u16.to_be_bytes()); // frames per sample
        let name = b"None";
        let mut nb = [0u8; 32];
        nb[0] = name.len() as u8;
        nb[1..=name.len()].copy_from_slice(name);
        b.extend_from_slice(&nb);
        b.extend_from_slice(&self.depth().to_be_bytes());
        b.extend_from_slice(&(-1i16).to_be_bytes()); // no colour table
        b
    }
}

impl VideoEncoder for Raw {
    fn sample_entry(&self) -> SampleEntry {
        let fourcc = FourCc(*b"raw ");
        SampleEntry {
            format: fourcc,
            data_reference_index: 1,
            // Written verbatim; `video` makes the track a video track with the right size.
            codec: CodecConfig::Unknown { fourcc, raw: self.description() },
            video: Some(VideoParams { width: self.w as u16, height: self.h as u16, depth: self.depth(), ..Default::default() }),
            audio: None,
            bitrate: None,
        }
    }

    fn input(&self, _: effectcraft_project::BitDepth) -> Input {
        Input::Rgba8
    }

    fn take_sample(&self, pixels: &mut Arc<Pixels>) -> Option<Packet> {
        // ARGB has exactly the RGBA allocation's stride. Do not keep spare
        // capacity alive in the mux, or disturb a held or cached picture.
        if !self.alpha {
            return None;
        }
        let row = self.row_bytes();
        let size = row.checked_mul(self.h as usize)?;
        let Pixels::Rgba(rgba) = Arc::get_mut(pixels)? else { return None };
        if rgba.len() != size || rgba.capacity() != size {
            return None;
        }
        let mut data = std::mem::take(rgba);
        data.par_chunks_exact_mut(row).with_min_len(8).for_each(|line| {
            let pixels = line.as_chunks_mut::<4>().0;
            let span = argb_span(pixels);
            for pixel in &mut pixels[span] {
                let [r, g, b, a] = *pixel;
                *pixel = [a, r, g, b];
            }
        });
        Some(Packet { data, key: true, cto: 0 })
    }

    fn encode(&mut self, pixels: &Pixels, _index: u64) -> Result<Vec<Packet>> {
        let Pixels::Rgba(rgba) = pixels else {
            return Err(ExportError::Encode("uncompressed video requires RGBA".into()));
        };
        let (w, h) = (self.w as usize, self.h as usize);
        let row = self.row_bytes();
        let size = row.checked_mul(h).ok_or_else(|| ExportError::Encode("frame too large".into()))?;
        let pixels = rgba.as_chunks::<4>().0;
        if pixels.len() / w < h {
            return Err(ExportError::Encode("short frame".into()));
        }
        // A large MOV can be capped at one encoder. Give its rows to the
        // pool too, leaving the odd-width RGB padding byte untouched.
        let mut data = vec![0u8; size];
        data.par_chunks_exact_mut(row).zip(pixels.par_chunks_exact(w)).with_min_len(8).for_each(|(out, src)| {
            if self.alpha {
                let span = argb_span(src);
                let dst = &mut out.as_chunks_mut::<4>().0[span.clone()];
                for (o, &[r, g, b, a]) in dst.iter_mut().zip(&src[span]) {
                    *o = [a, r, g, b];
                }
            } else {
                for (o, &[r, g, b, _]) in out.as_chunks_mut::<3>().0.iter_mut().zip(src) {
                    *o = [r, g, b];
                }
            }
        });
        Ok(vec![Packet { data, key: true, cto: 0 }])
    }

    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_rows_are_padded_to_even_bytes() {
        let mut r = Raw::new(3, 2, false).unwrap();
        let rgba: Vec<u8> = (0..24).collect();
        let p = r.encode(&Pixels::Rgba(rgba), 0).unwrap();
        assert_eq!(p[0].data, [0, 1, 2, 4, 5, 6, 8, 9, 10, 0, 12, 13, 14, 16, 17, 18, 20, 21, 22, 0]);
        assert_eq!(r.sample_entry().video.unwrap().depth, 24);
    }

    #[test]
    fn argb_moves_alpha_first() {
        let mut r = Raw::new(1, 1, true).unwrap();
        assert_eq!(r.encode(&Pixels::Rgba(vec![10, 20, 30, 40]), 0).unwrap()[0].data, [40, 10, 20, 30]);
        let e = r.sample_entry();
        let CodecConfig::Unknown { raw, .. } = e.codec else { panic!("raw entry") };
        assert_eq!(raw.len(), 78);
        assert_eq!(&raw[74..76], &32u16.to_be_bytes());
    }

    #[test]
    fn declining_a_raw_transfer_leaves_the_original_input_for_the_borrowed_encoder() {
        let raw = Raw::new(3, 1, true).unwrap();
        let rgb = Raw::new(3, 1, false).unwrap();
        let mut exact = Arc::new(Pixels::Rgba((0..12).collect()));
        assert!(rgb.take_sample(&mut exact).is_none());
        let observer = Arc::downgrade(&exact);
        assert!(raw.take_sample(&mut exact).is_none());
        assert!(matches!(&*observer.upgrade().unwrap(), Pixels::Rgba(bytes) if bytes.iter().copied().eq(0u8..12)));
        for (len, capacity) in [(11, 11), (13, 13), (12, 24)] {
            let mut bytes = Vec::with_capacity(capacity);
            bytes.resize(len, 17);
            let mut input = Arc::new(Pixels::Rgba(bytes));
            assert!(raw.take_sample(&mut input).is_none());
            assert!(matches!(&*input, Pixels::Rgba(bytes) if bytes.len() == len && bytes.iter().all(|&v| v == 17)));
        }
    }

    #[test]
    fn sparse_argb_keeps_isolated_edge_pixels_and_hidden_colour_on_both_paths() {
        for w in [1, 15, 16, 17, 33, 257] {
            let mut raw = Raw::new(w, 1, true).unwrap();
            let w = w as usize;
            for x in 0..w {
                let mut input = vec![0; 4 * w];
                let mut expected = vec![0; 4 * w];
                input[4 * x..4 * x + 4].copy_from_slice(&[9, 19, 29, 0]);
                expected[4 * x..4 * x + 4].copy_from_slice(&[0, 9, 19, 29]);
                // A second island across the clear interior.
                let other = 4 * (w - x - 1);
                if other != 4 * x {
                    input[other + 3] = 127;
                    expected[other] = 127;
                }
                let mut frame = Arc::new(Pixels::Rgba(input));
                assert_eq!(raw.encode(&frame, 0).unwrap()[0].data, expected);
                assert_eq!(raw.take_sample(&mut frame).unwrap().data, expected);
            }
        }
    }

    #[test]
    fn odd_width_rows_keep_order_and_reject_a_short_final_row() {
        let (w, h) = (129, 71);
        let input: Vec<_> = (0..w * h).map(|i| [i as u8, (i / w) as u8, (i / 11) as u8, (i * 3) as u8]).collect();
        for alpha in [false, true] {
            let mut raw = Raw::new(w, h, alpha).unwrap();
            let packets = raw.encode(&Pixels::Rgba(input.as_flattened().to_vec()), 0).unwrap();
            let mut expected = Vec::new();
            for row in input.chunks_exact(w as usize) {
                for p in row {
                    if alpha {
                        expected.push(p[3]);
                    }
                    expected.extend_from_slice(&p[..3]);
                }
                if !alpha {
                    expected.push(0);
                }
            }
            assert!(packets[0].data == expected);
            assert!(raw.encode(&Pixels::Rgba(input.as_flattened()[1..].to_vec()), 1).is_err());
        }
    }

    #[test]
    fn hostile_sizes_are_errors() {
        assert!(Raw::new(0, 1, false).is_err());
        assert!(Raw::new(70_000, 1, true).is_err());
        assert!(Raw::new(2, 2, true).unwrap().encode(&Pixels::Rgba(vec![0; 4]), 0).is_err());
    }
}
