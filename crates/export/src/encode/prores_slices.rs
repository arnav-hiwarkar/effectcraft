//! Within one progressive ProRes picture, a repeated 8-macroblock slice needs
//! one native encode. Only use the result if the full picture fits at q=1.
//! See SMPTE RDD 36:2015 sections 4–5 and the rate proof in expand().

use std::collections::{HashMap, hash_map::Entry};

use craft_video::prores::header::row_slice_widths;
use craft_video::prores::{AlphaType, ChromaFormat, Encoder, Frame, FrameHeader, Interlace, PictureHeader};

use super::{Pixels, ProRes, rgba_rows_to_yuv_10};

const WIDTH: usize = 128;
const HEIGHT: usize = 16;
const ROW_BYTES: usize = WIDTH * 4;

#[cfg(test)]
std::thread_local! {
    static ACCEPTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Column<R> {
    // Borrow one strip of source rows per representative slice.
    rows: Vec<R>,
    // Original raster order -> column slice.
    order: Vec<usize>,
}

fn plan<R: Eq + std::hash::Hash>(w: usize, h: usize, read: impl Fn(usize, usize) -> R) -> Option<Column<R>> {
    // The separately encoded right strip must be small relative to the
    // shared columns, and at most as tall as the representative column.
    if w == 0 || h == 0 || (!w.is_multiple_of(WIDTH) && (w < 4 * WIDTH || h > 512 * HEIGHT)) {
        return None;
    }
    let columns = w / WIDTH;
    let count = columns * h.div_ceil(HEIGHT);
    if !(32..=usize::from(u16::MAX)).contains(&count) {
        return None;
    }
    // Bound the planar column at 8 MiB for 4444. Keep only indices until
    // there is enough reuse to justify gathering or converting pixels.
    let limit = (count / 8).min(512);
    let row = |slice: usize, dy: usize| {
        let x = slice % columns * WIDTH;
        let y = (slice / columns * HEIGHT + dy).min(h - 1);
        read(x, y)
    };
    let mut candidates = HashMap::<R, usize>::new();
    // A line of background above a glyph often matches a completely blank
    // slice. Keep the first candidate hot and index only its exceptions by
    // the remaining rows. Every map key borrows the original picture.
    let mut variants = HashMap::<(usize, [R; HEIGHT - 1]), usize>::new();
    let mut sources = Vec::new();
    let mut order = Vec::with_capacity(count);
    for slice in 0..count {
        let next = sources.len();
        let slot = match candidates.entry(row(slice, 0)) {
            Entry::Vacant(entry) => *entry.insert(next),
            Entry::Occupied(entry) => {
                let first = *entry.get();
                if (1..HEIGHT).all(|dy| row(sources[first], dy) == row(slice, dy)) {
                    first
                } else {
                    let tail = std::array::from_fn(|i| row(slice, i + 1));
                    *variants.entry((first, tail)).or_insert(next)
                }
            }
        };
        if slot == next {
            if next == limit {
                return None;
            }
            sources.push(slice);
        }
        order.push(slot);
    }
    let mut rows = Vec::with_capacity(sources.len() * HEIGHT);
    for slice in sources {
        for dy in 0..HEIGHT {
            rows.push(row(slice, dy));
        }
    }
    Some(Column { rows, order })
}

fn column(rgba: &[u8], w: usize, h: usize) -> Option<Column<&[u8]>> {
    if rgba.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    plan(w, h, |x, y| {
        let start = (y * w + x) * 4;
        &rgba[start..start + ROW_BYTES]
    })
}

fn planar(parent: &ProRes, input: &Frame) -> Option<(Frame, Vec<usize>)> {
    let (w, h) = (input.width as usize, input.height as usize);
    let pixels = w.checked_mul(h)?;
    let dx = if input.chroma == ChromaFormat::Yuv444 { 1 } else { 2 };
    let cw = w.div_ceil(dx);
    let chroma_len = cw.checked_mul(h)?;
    let depth = if dx == 1 { 12 } else { 10 };
    if (input.width, input.height) != (parent.w, parent.h) || input.chroma != parent.chroma() || input.interlace != Interlace::Progressive
        || input.bit_depth != depth
        || input.y.len() != pixels || input.cb.len() != chroma_len || input.cr.len() != chroma_len
        || input.alpha.as_ref().map(Vec::len) != parent.alpha.then_some(pixels)
    {
        return None;
    }
    let Column { rows, order } = plan(w, h, |x, y| {
        let i = y * w + x;
        let start = y * cw + x / dx;
        let c = start..start + WIDTH / dx;
        [&input.y[i..i + WIDTH], &input.cb[c.clone()], &input.cr[c], input.alpha.as_ref().map_or(&[][..], |a| &a[i..i + WIDTH])]
    })?;
    let mut f = Frame::new(WIDTH as u32, rows.len() as u32, input.chroma, input.bit_depth, parent.alpha).ok()?;
    f.color = input.color;
    f.aspect_ratio = input.aspect_ratio;
    f.frame_rate_code = input.frame_rate_code;
    for (row, [y, cb, cr, alpha]) in rows.into_iter().enumerate() {
        let i = row * WIDTH;
        let c = i / dx..(i + WIDTH) / dx;
        f.y[i..i + WIDTH].copy_from_slice(y);
        f.cb[c.clone()].copy_from_slice(cb);
        f.cr[c].copy_from_slice(cr);
        if let Some(a) = &mut f.alpha {
            a[i..i + WIDTH].copy_from_slice(alpha);
        }
    }
    Some((f, order))
}

// The split is on both a conversion block and a chroma pair. Keep the
// native visible width so the encoder itself pads the right and bottom.
// Called only after column/planar has checked every source length.
fn right_strip(parent: &ProRes, pixels: &Pixels, width: usize) -> Option<Frame> {
    let (w, h) = (parent.w as usize, parent.h as usize);
    let chroma = parent.chroma();
    match pixels {
        Pixels::Rgba(rgba) => {
            let mut f = Frame::new(width as u32, parent.h, chroma, 10, parent.alpha).ok()?;
            let source = |row: usize| {
                let end = (row + 1) * w * 4;
                &rgba[end - width * 4..end]
            };
            rgba_rows_to_yuv_10(source, (width, h), chroma == ChromaFormat::Yuv444, &mut f.y, &mut f.cb, &mut f.cr, f.alpha.as_deref_mut());
            Some(f)
        }
        Pixels::ProRes(Ok(input)) => {
            let mut f = Frame::new(width as u32, parent.h, chroma, input.bit_depth, parent.alpha).ok()?;
            let copy = |src: &[u16], dst: &mut [u16]| {
                let (stride, n) = (src.len() / h, dst.len() / h);
                for (row, out) in src.chunks_exact(stride).zip(dst.chunks_exact_mut(n)) {
                    out.copy_from_slice(&row[stride - n..]);
                }
            };
            copy(&input.y, &mut f.y);
            copy(&input.cb, &mut f.cb);
            copy(&input.cr, &mut f.cr);
            if let Some(a) = &mut f.alpha {
                copy(input.alpha.as_ref()?, a);
            }
            Some(f)
        }
        _ => None,
    }
}

pub(super) fn encode(parent: &ProRes, pixels: &Pixels) -> Option<Vec<u8>> {
    let width = u16::try_from(parent.w).ok()?;
    let height = u16::try_from(parent.h).ok()?;
    let mut cfg = parent.enc.config().clone();
    if cfg.log2_slice_mbs != 3 || (cfg.width, cfg.height) != (parent.w, parent.h) {
        return None;
    }
    let (f, order) = match pixels {
        Pixels::ProRes(Ok(input)) => planar(parent, input)?,
        Pixels::Rgba(rgba) => {
            let Column { rows, order } = column(rgba, width.into(), height.into())?;
            let chroma = parent.chroma();
            let mut f = Frame::new(WIDTH as u32, rows.len() as u32, chroma, 10, parent.alpha).ok()?;
            let full = chroma == ChromaFormat::Yuv444;
            rgba_rows_to_yuv_10(|i| rows[i], (WIDTH, rows.len()), full, &mut f.y, &mut f.cb, &mut f.cr, f.alpha.as_deref_mut());
            (f, order)
        }
        _ => return None,
    };
    cfg.width = f.width;
    cfg.height = f.height;
    // Give each eight-macroblock slice room for the full 16-bit length. This is
    // only the probe budget. The original encoder's target governs delivery.
    cfg.bits_per_mb = Some(1 << 16);
    let encoded = Encoder::with_config(cfg.clone()).encode(&f).ok()?;
    let unique = f.height as usize / HEIGHT;
    drop(f);
    let remainder = usize::from(width) % WIDTH;
    let edge = if remainder == 0 {
        None
    } else {
        let strip = right_strip(parent, pixels, remainder)?;
        cfg.width = strip.width;
        cfg.height = strip.height;
        Some(Encoder::with_config(cfg).encode(&strip).ok()?)
    };
    let result = expand(&encoded, edge.as_deref(), &order, width, height, parent.enc.target_frame_bytes())?;
    #[cfg(test)]
    ACCEPTED.set(ACCEPTED.get() + 1);
    log::debug!(target: "effectcraft_export", "ProRes encoded {unique} of {} full slices at q=1, right strip {remainder}px", order.len());
    Some(result)
}

// The native frame target charges headers and padded colour, excluding
// lossless alpha. Only discount alpha for the exact layout we produce:
// three explicit colour lengths followed by a nonempty alpha payload.
fn charged_bytes(slice: &[u8], alpha: AlphaType) -> Option<usize> {
    let &[tag, q, ..] = slice else { return None };
    if q != 1 {
        return None;
    }
    match alpha {
        AlphaType::None if tag == 6 << 3 && slice.len() >= 6 => Some(slice.len()),
        AlphaType::Bits16 if tag == 8 << 3 => {
            let mut charged = 8usize;
            for &size in slice.get(2..8)?.as_chunks::<2>().0 {
                let length = usize::from(u16::from_be_bytes(size));
                if length == 0 {
                    return None;
                }
                charged = charged.checked_add(length)?;
            }
            (charged < slice.len()).then_some(charged)
        }
        _ => None,
    }
}

struct Picture<'a> {
    header: FrameHeader,
    picture: PictureHeader,
    offset: usize,
    slices: Vec<(&'a [u8], usize)>,
}

fn parse_picture(encoded: &[u8]) -> Option<Picture<'_>> {
    let (header, offset, end) = FrameHeader::parse(encoded).ok()?;
    let picture = encoded.get(offset..end)?;
    let ph = PictureHeader::parse(picture).ok()?;
    if end != encoded.len() || header.header_size != 20 || ph.header_size != 8 || ph.log2_slice_mbs != 3 || ph.picture_size != picture.len() {
        return None;
    }
    let (lengths, mut payload) = picture.get(ph.header_size..)?.split_at_checked(2 * ph.num_slices)?;
    let mut slices = Vec::with_capacity(ph.num_slices);
    for &size in lengths.as_chunks::<2>().0 {
        let (slice, rest) = payload.split_at_checked(usize::from(u16::from_be_bytes(size)))?;
        slices.push((slice, charged_bytes(slice, header.alpha)?));
        payload = rest;
    }
    payload.is_empty().then_some(Picture { header, picture: ph, offset, slices })
}

// The pinned native encoder tries q=1 first. At this minimum there is
// no finer redistribution. Both encodes already satisfy the same 16-bit
// slice length limit including alpha. Recheck when rate control changes.
fn expand(encoded: &[u8], edge: Option<&[u8]>, order: &[usize], width: u16, height: u16, target: usize) -> Option<Vec<u8>> {
    let Picture { mut header, picture: mut ph, offset, slices } = parse_picture(encoded)?;
    let columns = usize::from(width) / WIDTH;
    let rows = usize::from(height).div_ceil(HEIGHT);
    if columns == 0 || rows == 0 || header.width as usize != WIDTH || header.height as usize != ph.num_slices * HEIGHT || order.len() != columns * rows {
        return None;
    }
    let remainder = usize::from(width) % WIDTH;
    let trailing = row_slice_widths(remainder.div_ceil(16), ph.log2_slice_mbs).len();
    let count = (columns + trailing).checked_mul(rows)?;
    u16::try_from(count).ok()?;
    let right = match (edge, remainder) {
        (None, 0) => Vec::new(),
        (Some(bytes), n) if n > 0 => {
            let strip = parse_picture(bytes)?;
            header.width = n as u16;
            header.height = height;
            if strip.header != header || strip.slices.len() != rows * trailing {
                return None;
            }
            strip.slices
        }
        _ => return None,
    };
    let mut total = offset + ph.header_size + 2 * count;
    let mut charged = total;
    let mut output = Vec::with_capacity(count);
    for (row, slots) in order.chunks_exact(columns).enumerate() {
        let tail = &right[row * trailing..(row + 1) * trailing];
        for item in slots.iter().map(|&slot| slices.get(slot)).chain(tail.iter().map(Some)) {
            let &(slice, cost) = item?;
            total = total.checked_add(slice.len())?;
            charged = charged.checked_add(cost)?;
            if charged > target {
                return None;
            }
            output.push(slice);
        }
    }
    header.width = width;
    header.height = height;
    ph.num_slices = count;
    ph.picture_size = total - offset;
    let frame_size = u32::try_from(total).ok()?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&frame_size.to_be_bytes());
    out.extend_from_slice(&encoded[4..8]);
    out.extend_from_slice(&header.write());
    ph.write(&mut out);
    for slice in &output {
        out.extend_from_slice(&(slice.len() as u16).to_be_bytes());
    }
    for slice in output {
        out.extend_from_slice(slice);
    }
    (out.len() == total).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{Channels, ColorInfo, ProResProfile, VideoEncoder};

    fn encoder(profile: ProResProfile, w: u32, h: u32) -> ProRes {
        let channels = if profile.is_4444() { Channels::Rgba } else { Channels::Rgb };
        ProRes::new(w, h, profile, channels, ColorInfo::Nclc { primaries: 9, transfer: 16, matrix: 9 })
    }

    #[test]
    fn movie_submissions_share_full_columns_and_preserve_the_native_right_edge() {
        use crate::encode::priors;
        use std::sync::Arc;

        for (w, profile) in [(1080, ProResProfile::Hq), (625, ProResProfile::P4444), (513, ProResProfile::Standard), (601, ProResProfile::P4444Xq)] {
            let h = 125;
            let mut rgba = [82, 11, 129, 255u8].repeat(w * h);
            for y in 0..h {
                // Borrow a varying row from alternating columns, including
                // the partially visible final slice row.
                let x = (y / HEIGHT % 2) * WIDTH;
                let start = (y * w + x) * 4;
                for pixel in rgba[start..start + ROW_BYTES].chunks_exact_mut(4) {
                    pixel[1] += (y % HEIGHT) as u8;
                    pixel[3] -= (y % HEIGHT) as u8;
                }
                let at = (y * w + w - 1) * 4;
                rgba[at] = (y / HEIGHT * 9) as u8;
                rgba[at + 3] = (y * 43) as u8;
            }
            let pixels = Arc::new(Pixels::Rgba(rgba));
            let mut enc = encoder(profile, w as u32, h as u32);
            let mut reference = encoder(profile, w as u32, h as u32);
            reference.share_slices = false;
            let native = reference.encode(&pixels, 0).unwrap().remove(0);
            let before = ACCEPTED.get();
            let a = priors::submit(None, &mut enc, &pixels, 0).unwrap();
            let b = priors::submit_shared(None, &mut enc, &pixels, 1).unwrap();
            let enabled = crate::switch::Exact::ProResSlices.on();
            assert_eq!(ACCEPTED.get() - before, if enabled { 2 } else { 0 }, "{w} {profile:?}");
            assert_eq!(a[0].data, native.data);
            assert_eq!(b[0].data, native.data);
        }
    }

    #[test]
    fn odd_deep_chroma_and_final_alpha_survive_the_strip_split() {
        for profile in [ProResProfile::Standard, ProResProfile::P4444] {
            let mut enc = encoder(profile, 593, 127);
            let depth = if enc.alpha { 12 } else { 10 };
            let mut frame = Frame::new(enc.w, enc.h, enc.chroma(), depth, enc.alpha).unwrap();
            let stride = frame.chroma_width() as usize;
            frame.cb[3 * stride - 1] ^= 1;
            frame.cr[5 * stride] ^= 1;
            if let Some(a) = &mut frame.alpha {
                *a.last_mut().unwrap() ^= 1;
            }
            let pixels = Pixels::ProRes(Ok(frame));
            enc.share_slices = false;
            let native = enc.encode(&pixels, 0).unwrap().remove(0);
            assert_eq!(encode(&enc, &pixels).unwrap(), native.data);
        }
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
        let pixels = Pixels::Rgba(rgba);
        for profile in [Proxy, Lt, Standard, Hq, P4444, P4444Xq] {
            let mut enc = encoder(profile, w as u32, h as u32);
            let compact = encode(&enc, &pixels).expect("sparse picture should fit at q=1");
            enc.share_slices = false;
            let reference = enc.encode(&pixels, 0).unwrap().remove(0);
            assert_eq!(compact, reference.data, "{profile:?}");
            let decoded = craft_video::prores::decode_frame(&compact).unwrap();
            assert_eq!((decoded.width, decoded.height), (w as u32, h as u32));
            assert_eq!(decoded.alpha.is_some(), profile.is_4444());
        }
    }

    #[test]
    fn deep_column_keeps_low_chroma_and_alpha_bits() {
        for profile in [ProResProfile::Standard, ProResProfile::P4444Xq] {
            let mut enc = encoder(profile, 512, 123);
            let depth = if enc.alpha { 12 } else { 10 };
            let mut input = Frame::new(enc.w, enc.h, enc.chroma(), depth, enc.alpha).unwrap();
            let index = 8 * input.chroma_width() as usize + 13;
            input.cb[index] ^= 1;
            if let Some(a) = &mut input.alpha {
                *a.last_mut().unwrap() ^= 1;
            }
            let (gathered, order) = planar(&enc, &input).unwrap();
            assert_ne!(order[0], order[1]);
            assert_eq!(gathered.cb[8 * gathered.chroma_width() as usize + 13], input.cb[index]);
            if let Some(a) = gathered.alpha {
                assert_eq!(a.last(), input.alpha.as_ref().unwrap().last());
            }
            let pixels = Pixels::ProRes(Ok(input.clone()));
            enc.share_slices = false;
            let reference = enc.encode(&pixels, 0).unwrap().remove(0);
            assert_eq!(encode(&enc, &pixels).unwrap(), reference.data);
            input.cr.pop();
            assert!(planar(&enc, &input).is_none());
        }
    }

    #[test]
    fn detailed_alpha_can_exceed_the_colour_budget_without_changing_quantisation() {
        let mut enc = encoder(ProResProfile::P4444, WIDTH as u32, 32 * HEIGHT as u32);
        let block: Vec<_> = (0..WIDTH * HEIGHT).flat_map(|i| [23, 81, 19, (i * 73) as u8]).collect();
        let pixels = Pixels::Rgba(block.repeat(32));
        enc.share_slices = false;
        let native = enc.encode(&pixels, 0).unwrap().remove(0);
        assert!(native.data.len() > enc.enc.target_frame_bytes());
        let compact = encode(&enc, &pixels).expect("repeated lossless alpha does not consume the colour budget");
        assert_eq!(compact, native.data);

        let (_, offset, _) = FrameHeader::parse(&compact).unwrap();
        let ph = PictureHeader::parse(&compact[offset..]).unwrap();
        let first = offset + ph.header_size + 2 * ph.num_slices;
        let mut broken = compact;
        broken[first + 6..first + 8].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(expand(&broken, None, &[0; 32], WIDTH as u16, (32 * HEIGHT) as u16, usize::MAX).is_none());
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
        assert_eq!(column(&rgba, WIDTH, 32 * HEIGHT).unwrap().rows.concat(), block);
        let pixels = Pixels::Rgba(rgba);
        assert!(encode(&enc, &pixels).is_none());
        enc.share_slices = false;
        let reference = enc.encode(&pixels, 0).unwrap().remove(0);
        enc.share_slices = true;
        assert_eq!(enc.encode(&pixels, 0).unwrap()[0].data, reference.data);
    }

    #[test]
    fn expansion_refuses_a_single_byte_over_budget_or_a_coarser_quantizer() {
        let mut enc = encoder(ProResProfile::Standard, WIDTH as u32, HEIGHT as u32);
        let frame = Frame::new(enc.w, enc.h, enc.chroma(), 10, false).unwrap();
        let mut packet = enc.enc.encode(&frame).unwrap();
        let order = [0; 32];
        let deliver = |bytes: &[u8], target| expand(bytes, None, &order, WIDTH as u16, (HEIGHT * order.len()) as u16, target);
        let size = deliver(&packet, usize::MAX).unwrap().len();
        assert!(deliver(&packet, size).is_some());
        assert!(deliver(&packet, size - 1).is_none());

        let (_, offset, _) = FrameHeader::parse(&packet).unwrap();
        let ph = PictureHeader::parse(&packet[offset..]).unwrap();
        let first_slice = offset + ph.header_size + 2 * ph.num_slices;
        packet[first_slice + 1] = 2;
        assert!(deliver(&packet, usize::MAX).is_none());
    }

    #[test]
    fn alternating_identical_first_rows_reuse_each_distinct_interior() {
        let mut rgba = vec![0; ROW_BYTES * HEIGHT * 32];
        for (i, slice) in rgba.chunks_exact_mut(ROW_BYTES * HEIGHT).enumerate() {
            slice[ROW_BYTES * 7 + 3] = (i % 2) as u8;
            slice[ROW_BYTES * 15 + 8] = (i % 4 / 2) as u8;
        }
        let Column { rows, order } = column(&rgba, WIDTH, 32 * HEIGHT).unwrap();
        for (src, slot) in rgba.chunks_exact(ROW_BYTES * HEIGHT).zip(order) {
            assert_eq!(rows[slot * HEIGHT..][..HEIGHT].concat(), src);
        }
        // One more distinct tail exceeds this picture's representative cap.
        *rgba.last_mut().unwrap() = 1;
        assert!(column(&rgba, WIDTH, 32 * HEIGHT).is_none());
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
