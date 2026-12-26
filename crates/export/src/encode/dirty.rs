//! Reuse one worker's last converted ProRes planes. Compare *final* RGBA,
//! including alpha, so this also works across gaps, crops and resizes.

use rayon::prelude::*;

use super::{BLOCK, prores_alpha, prores_span};

// 4:2:2 has no vertical dependencies. Never split a horizontal pair or SIMD block.
const TILE: usize = 8 * BLOCK;

pub(super) struct Planes<'a> {
    pub y: &'a mut [u16],
    pub cb: &'a mut [u16],
    pub cr: &'a mut [u16],
    pub alpha: Option<&'a mut [u16]>,
}

pub(super) fn update(rgba: &[u8], old: &mut [u8], w: usize, full: bool, frame: Planes<'_>) {
    let step = if full { 1 } else { 2 };
    let cw = w.div_ceil(step);
    let mut alpha = frame.alpha.map(|a| a.chunks_mut(w));
    let rows: Vec<_> = frame
        .y
        .chunks_mut(w)
        .zip(frame.cb.chunks_mut(cw))
        .zip(frame.cr.chunks_mut(cw))
        .map(|((y, cb), cr)| (y, cb, cr, alpha.as_mut().and_then(Iterator::next)))
        .collect();
    rows.into_par_iter().zip(old.par_chunks_mut(4 * w)).zip(rgba.par_chunks(4 * w)).for_each(|(((y, cb, cr, mut a), prev), src)| {
        for (i, (tile, saved)) in src.chunks(4 * TILE).zip(prev.chunks_mut(4 * TILE)).enumerate() {
            if tile == saved {
                continue;
            }
            let x = i * TILE;
            let end = x + tile.len() / 4;
            let c = x / step..end.div_ceil(step);
            prores_span(tile.as_chunks::<4>().0, full, &mut y[x..end], &mut cb[c.clone()], &mut cr[c], &mut [0.; TILE], &mut [0.; TILE]);
            if let Some(alpha) = &mut a {
                prores_alpha(tile, &mut alpha[x..end]);
            }
            saved.copy_from_slice(tile);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{Channels, ColorInfo, ProRes, ProResProfile, VideoEncoder, rgba_to_yuv_10};

    #[test]
    fn retained_planes_match_new_encoder_packets_after_sparse_and_alpha_edits() {
        for (profile, channels) in [(ProResProfile::Hq, Channels::Rgb), (ProResProfile::P4444, Channels::Rgb), (ProResProfile::Hq, Channels::Rgba)] {
            let w = TILE + 16;
            let encoder = |dirty| {
                let mut enc = ProRes::new(w as u32, 16, profile, channels, ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
                enc.dirty = dirty;
                enc
            };
            let mut cached = encoder(true);
            let mut rgba: Vec<_> = (0..4 * w * 16).map(|n| (n * 37) as u8).collect();
            for (k, byte) in [0, 4 * TILE - 4, 4 * TILE + 1, rgba.len() - 1].into_iter().enumerate() {
                rgba[byte] ^= 255;
                let actual = cached.encode(&rgba, k as u64).unwrap();
                let expected = encoder(false).encode(&rgba, k as u64).unwrap();
                assert_eq!(actual[0].data, expected[0].data);
            }
        }
    }

    #[test]
    fn sparse_changes_match_full_planes_including_chroma_edges_and_alpha() {
        for (full, alpha) in [(false, false), (true, false), (true, true)] {
            for w in [1, TILE - 1, TILE, TILE + 1, 2 * TILE + 14] {
                let h = 5;
                let cw = if full { w } else { w.div_ceil(2) };
                let mut seed = 7u32;
                let mut next = || {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                };
                let mut rgba: Vec<_> = (0..w * h * 4).map(|_| next()).collect();
                let convert = |src: &[u8]| {
                    let (mut y, mut cb, mut cr) = (vec![0; w * h], vec![0; cw * h], vec![0; cw * h]);
                    rgba_to_yuv_10(src, w, h, full, &mut y, &mut cb, &mut cr);
                    let a = alpha.then(|| {
                        let mut a = vec![0; w * h];
                        prores_alpha(src, &mut a);
                        a
                    });
                    (y, cb, cr, a)
                };
                let mut old = rgba.clone();
                let mut actual = convert(&rgba);
                for i in 0..12 {
                    match i {
                        0 => (),
                        1 => *rgba.last_mut().unwrap() ^= 255,
                        2 => rgba[4 * (w - 1)] ^= 255,
                        3 => rgba.fill_with(&mut next),
                        _ => rgba[4 * (usize::from(next()) % w + (i % h) * w) + i % 4] ^= 123,
                    }
                    let (y, cb, cr, a) = &mut actual;
                    update(&rgba, &mut old, w, full, Planes { y, cb, cr, alpha: a.as_deref_mut() });
                    assert_eq!(old, rgba);
                    assert_eq!(actual, convert(&rgba));
                }
            }
        }
    }
}
