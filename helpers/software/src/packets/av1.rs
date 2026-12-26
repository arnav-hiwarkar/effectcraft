use std::io::{self, BufRead};

use super::{MAX_PACKET, Picture, Request, malformed};

pub(super) fn ivf(
    request: Request,
    mut stream: impl BufRead,
    mut emit: impl FnMut(Picture, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let mut header = [0; 32];
    stream.read_exact(&mut header)?;
    if &header[..12] != b"DKIF\0\0\x20\0AV01"
        || header[12..14] != (request.width as u16).to_le_bytes()
        || header[14..16] != (request.height as u16).to_le_bytes()
    {
        return Err(malformed("expected AV1 IVF v0 at requested dimensions"));
    }
    let word = |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
    let (rate, scale, count) = (word(16), word(20), word(24));
    if rate == 0 || u64::from(rate) * u64::from(request.fps_den) != u64::from(scale) * u64::from(request.fps_num) {
        return Err(malformed("IVF time base differs from requested frame grid"));
    }
    if count != 0 && count != u32::MAX && count != request.frames {
        return Err(malformed("inconsistent IVF frame count"));
    }

    let mut sequence = None;
    for index in 0..request.frames {
        let mut size = [0; 4];
        let mut timestamp = [0; 8];
        stream.read_exact(&mut size)?;
        stream.read_exact(&mut timestamp)?;
        let len = u32::from_le_bytes(size) as usize;
        if !(1..=MAX_PACKET).contains(&len) || u64::from_le_bytes(timestamp) != u64::from(index) {
            return Err(malformed("invalid IVF packet length or nonconsecutive timestamp"));
        }
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes)?;
        let picture = temporal_unit(&bytes, &mut sequence)?;
        emit(picture, bytes)?;
    }
    if !stream.fill_buf()?.is_empty() {
        return Err(malformed("trailing bytes after last IVF packet"));
    }
    Ok(())
}

fn take_byte(bytes: &mut &[u8]) -> io::Result<u8> {
    let (&byte, rest) = bytes.split_first().ok_or_else(|| malformed("truncated OBU"))?;
    *bytes = rest;
    Ok(byte)
}

fn obu_size(bytes: &mut &[u8]) -> io::Result<usize> {
    let mut len = 0u64;
    for shift in (0..56).step_by(7) {
        let byte = take_byte(bytes)?;
        len |= u64::from(byte & 0x7f) << shift;
        if byte < 128 {
            return usize::try_from(len).map_err(|_| malformed("OBU size overflow"));
        }
    }
    Err(malformed("unterminated OBU size"))
}

// Narrow low-overhead subset. Check the frame header prefix only. Parsing
// sequence dimensions, colour and all later syntax belongs to validation.
fn temporal_unit(mut bytes: &[u8], sequence: &mut Option<Vec<u8>>) -> io::Result<Picture> {
    let mut picture = None;
    let mut first = true;
    let mut in_band = false;
    let mut separate_tiles = false;
    let mut has_tiles = false;
    while !bytes.is_empty() {
        let header = take_byte(&mut bytes)?;
        if header & 0x83 != 2 {
            return Err(malformed("invalid OBU header or missing size field"));
        }
        if header & 4 != 0 && take_byte(&mut bytes)? & 0x1f != 0 {
            return Err(malformed("spatial layers or reserved OBU extension bits"));
        }
        let len = obu_size(&mut bytes)?;
        let (payload, rest) = bytes.split_at_checked(len).ok_or_else(|| malformed("truncated OBU payload"))?;
        bytes = rest;
        match (header >> 3) & 15 {
            1 if picture.is_none() && !in_band => {
                if !(2..=4096).contains(&len) || payload[0] & 0xf8 != 0 {
                    return Err(malformed("expected non-still Main sequence header"));
                }
                if sequence.as_deref().is_some_and(|previous| previous != payload) {
                    return Err(malformed("AV1 sequence changed"));
                }
                *sequence = Some(payload.to_vec());
                in_band = true;
            }
            2 if first && len == 0 => {}
            kind @ (3 | 6) if picture.is_none() && sequence.is_some() && len >= 2 => {
                // No show_existing_frame, hidden frames, intra-only or switch frames.
                picture = Some(match payload[0] & 0xf0 {
                    0x10 if in_band => Picture::Av1ShownKey,
                    0x30 => Picture::Av1ShownInter,
                    _ => return Err(malformed("unsupported AV1 frame or key without sequence")),
                });
                separate_tiles = kind == 3;
            }
            4 if separate_tiles && len > 0 => has_tiles = true,
            5 if len > 0 => {}
            15 => {}
            _ => return Err(malformed("unexpected OBU type, order or duplicate picture")),
        }
        first = false;
    }
    if separate_tiles && !has_tiles {
        return Err(malformed("AV1 frame header without tiles"));
    }
    picture.ok_or_else(|| malformed("no displayed AV1 frame"))
}
