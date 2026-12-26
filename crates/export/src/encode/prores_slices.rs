//! Within one progressive ProRes picture, a repeated 8-macroblock slice needs
//! one native encode. Only use the result if the full picture fits at q=1.
//! See SMPTE RDD 36:2015 sections 4–5 and the rate proof in expand().

use std::collections::HashMap;

use craft_video::prores::{ChromaFormat, Encoder, Frame, FrameHeader, PictureHeader};

use super::{ProRes, rgba_to_yuv_10};

const WIDTH: usize = 128;
const HEIGHT: usize = 16;
const ROW_BYTES: usize = WIDTH * 4;

struct Column {
    // A narrow RGBA picture, one slice per macroblock row.
    rgba: Vec<u8>,
    // Original raster order -> column slice.
    order: Vec<usize>,
}

fn column(rgba: &[u8], w: usize, h: usize) -> Option<Column> {
    // No horizontal padding or shorter terminal slices. Every slice starts
    // on both a conversion block and a chroma-pair boundary.
    if w == 0 || h == 0 || !w.is_multiple_of(WIDTH) || rgba.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let columns = w / WIDTH;
    let count = columns * h.div_ceil(HEIGHT);
    if !(32..=usize::from(u16::MAX)).contains(&count) {
        return None;
    }
    // Cap the extra RGBA at 4 MiB, and stop early on dense footage. Keep
    // only indices until there is enough reuse to justify gathering pixels.
    let limit = (count / 8).min(512);
    let row = |slice: usize, dy: usize| {
        let x = slice % columns * WIDTH;
        let y = (slice / columns * HEIGHT + dy).min(h - 1);
        let start = (y * w + x) * 4;
        &rgba[start..start + ROW_BYTES]
    };
    let mut candidates = HashMap::<&[u8], usize>::new();
    let mut sources = Vec::new();
    let mut order = Vec::with_capacity(count);
    for slice in 0..count {
        // Map equality proves the first row. Always check the other 15,
        // including alpha. A collision only displaces a reuse opportunity.
        let key = row(slice, 0);
        if let Some(&slot) = candidates.get(key)
            && (1..HEIGHT).all(|dy| row(sources[slot], dy) == row(slice, dy))
        {
            order.push(slot);
            continue;
        }
        if sources.len() == limit {
            return None;
        }
        let slot = sources.len();
        candidates.insert(key, slot);
        sources.push(slice);
        order.push(slot);
    }
    let mut packed = Vec::with_capacity(sources.len() * ROW_BYTES * HEIGHT);
    for slice in sources {
        for dy in 0..HEIGHT {
            packed.extend_from_slice(row(slice, dy));
        }
    }
    Some(Column { rgba: packed, order })
}

pub(super) fn encode(parent: &ProRes, rgba: &[u8]) -> Option<Vec<u8>> {
    let width = u16::try_from(parent.w).ok()?;
    let height = u16::try_from(parent.h).ok()?;
    let mut cfg = parent.enc.config().clone();
    if cfg.log2_slice_mbs != 3 || (cfg.width, cfg.height) != (parent.w, parent.h) {
        return None;
    }
    let Column { rgba, order } = column(rgba, width.into(), height.into())?;
    let rows = rgba.len() / ROW_BYTES;
    cfg.width = WIDTH as u32;
    cfg.height = rows as u32;
    // Give each 8-MB slice room for the full 16-bit slice length. This is
    // only the probe budget. The original encoder's target governs delivery.
    cfg.bits_per_mb = Some(1 << 16);
    let chroma = parent.chroma();
    let mut f = Frame::new(cfg.width, cfg.height, chroma, 10, parent.alpha).ok()?;
    rgba_to_yuv_10(&rgba, (WIDTH, rows), chroma == ChromaFormat::Yuv444, &mut f.y, &mut f.cb, &mut f.cr, f.alpha.as_deref_mut());
    let encoded = Encoder::with_config(cfg).encode(&f).ok()?;
    let result = expand(&encoded, &order, width, height, parent.enc.target_frame_bytes())?;
    log::debug!(target: "effectcraft_export", "ProRes encoded {} of {} slices at q=1", rows / HEIGHT, order.len());
    Some(result)
}

// The pinned native encoder tries q=1 first. It charges the frame, picture,
// table and slice headers plus byte-padded colour components. Counting *all*
// bytes here also charges alpha, so a fit proves the full encode would select
// q=1. At this minimum there is no finer redistribution. The column's slice
// sizes already satisfy the same per-slice limit. Changing native rate control
// requires rechecking this argument and the packet equivalence tests.
fn expand(encoded: &[u8], order: &[usize], width: u16, height: u16, target: usize) -> Option<Vec<u8>> {
    let (mut header, offset, end) = FrameHeader::parse(encoded).ok()?;
    let picture = encoded.get(offset..end)?;
    let mut ph = PictureHeader::parse(picture).ok()?;
    if end != encoded.len() || header.header_size != 20 || header.width as usize != WIDTH || header.height as usize != ph.num_slices * HEIGHT
        || ph.header_size != 8 || ph.log2_slice_mbs != 3 || ph.picture_size != picture.len()
        || order.len() != usize::from(width) / WIDTH * usize::from(height).div_ceil(HEIGHT)
    {
        return None;
    }
    let (lengths, mut payload) = picture.get(ph.header_size..)?.split_at_checked(2 * ph.num_slices)?;
    let mut slices = Vec::with_capacity(ph.num_slices);
    for &size in lengths.as_chunks::<2>().0 {
        let (slice, rest) = payload.split_at_checked(usize::from(u16::from_be_bytes(size)))?;
        if slice.len() < 6 || slice[1] != 1 {
            return None;
        }
        slices.push(slice);
        payload = rest;
    }
    if !payload.is_empty() {
        return None;
    }
    let mut total = offset + ph.header_size + 2 * order.len();
    for &slot in order {
        total = total.checked_add(slices.get(slot)?.len())?;
        if total > target {
            return None;
        }
    }
    header.width = width;
    header.height = height;
    ph.num_slices = order.len();
    ph.picture_size = total - offset;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&u32::try_from(total).ok()?.to_be_bytes());
    out.extend_from_slice(&encoded[4..8]);
    out.extend_from_slice(&header.write());
    ph.write(&mut out);
    for &slot in order {
        out.extend_from_slice(&(slices[slot].len() as u16).to_be_bytes());
    }
    for &slot in order {
        out.extend_from_slice(slices[slot]);
    }
    (out.len() == total).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{Channels, ColorInfo, Pixels, ProResProfile, VideoEncoder};

    fn encoder(profile: ProResProfile, w: u32, h: u32) -> ProRes {
        let channels = if profile.is_4444() { Channels::Rgba } else { Channels::Rgb };
        ProRes::new(w, h, profile, channels, ColorInfo::Nclc { primaries: 9, transfer: 16, matrix: 9 })
    }

    #[test]
    fn repeated_slices_match_full_native_packets_including_alpha_and_bottom_extension() {
        use ProResProfile::*;
        let (w, h) = (512, 123);
        let row: Vec<_> = (0..w).flat_map(|x| [if x % WIDTH < 64 { 80 } else { 32 }, 47, 95, 255u8]).collect();
        let mut rgba = row.repeat(h);
        // The first rows of every slice match. The interior colour exception
        // and last visible alpha sample must survive deduplication and padding.
        rgba[(w * 46 + 19) * 4] = 220;
        *rgba.last_mut().unwrap() = 17;
        for profile in [Proxy, Lt, Standard, Hq, P4444, P4444Xq] {
            let mut enc = encoder(profile, w as u32, h as u32);
            let compact = encode(&enc, &rgba).expect("sparse picture should fit at q=1");
            enc.share_slices = false;
            let reference = enc.encode(&Pixels::Rgba(rgba.clone()), 0).unwrap().remove(0);
            assert_eq!(compact, reference.data, "{profile:?}");
            let decoded = craft_video::prores::decode_frame(&compact).unwrap();
            assert_eq!((decoded.width, decoded.height), (w as u32, h as u32));
            assert_eq!(decoded.alpha.is_some(), profile.is_4444());
        }
    }

    #[test]
    fn repeated_noise_must_still_fit_the_original_rate_target() {
        let mut seed = 1u32;
        let block: Vec<_> = (0..ROW_BYTES * HEIGHT)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let rgba = block.repeat(32);
        let mut enc = encoder(ProResProfile::Proxy, WIDTH as u32, 32 * HEIGHT as u32);
        assert_eq!(column(&rgba, WIDTH, 32 * HEIGHT).unwrap().rgba, block);
        assert!(encode(&enc, &rgba).is_none());
        let pixels = Pixels::Rgba(rgba);
        enc.share_slices = false;
        let reference = enc.encode(&pixels, 0).unwrap().remove(0);
        enc.share_slices = true;
        assert_eq!(enc.encode(&pixels, 0).unwrap()[0].data, reference.data);
    }

    #[test]
    fn dense_and_short_horizontal_slices_decline() {
        let mut dense = vec![0; ROW_BYTES * HEIGHT * 32];
        for (id, slice) in dense.chunks_exact_mut(ROW_BYTES * HEIGHT).enumerate() {
            slice[ROW_BYTES * 15 + 3] = id as u8;
        }
        assert!(column(&dense, WIDTH, 32 * HEIGHT).is_none());
        assert!(column(&vec![0; (WIDTH + 1) * 4 * 512], WIDTH + 1, 512).is_none());
        assert!(column(&dense[1..], WIDTH, 32 * HEIGHT).is_none());
    }
}
