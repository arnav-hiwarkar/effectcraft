use std::io::{self, BufRead};

use super::{MAX_PACKET, Picture, malformed};

#[derive(Default)]
struct AccessUnit {
    aud: bool,
    parameter_sets: u8,
    picture: Option<Picture>,
}

impl AccessUnit {
    fn nal(&mut self, bytes: &[u8]) -> io::Result<()> {
        // Single layer, temporal_id_plus1 = 1. A slice needs at least its
        // first_slice_segment_in_pic_flag in addition to the two-byte header.
        if bytes.len() < 3 || bytes[0] & 0x81 != 0 || bytes[1] != 1 {
            return Err(malformed("invalid or layered HEVC NAL header"));
        }
        let kind = bytes[0] >> 1;
        if !self.aud && kind != 35 {
            return Err(malformed("expected HEVC access unit delimiter"));
        }
        match kind {
            35 if !self.aud => self.aud = true,
            32..=34 if self.picture.is_none() => self.parameter_sets |= 1 << (kind - 32),
            39 if self.picture.is_none() => {}
            40 if self.picture.is_some() => {}
            0 | 1 | 19 | 20 => {
                let picture = if kind >= 19 { Picture::HevcIdr } else { Picture::HevcTrail };
                let first = bytes[2] & 0x80 != 0;
                if first != self.picture.is_none() || self.picture.is_some_and(|prev| prev != picture) {
                    return Err(malformed("missing first slice or multiple HEVC pictures per AUD"));
                }
                self.picture = Some(picture);
            }
            _ => return Err(malformed("unexpected HEVC NAL type or order")),
        }
        Ok(())
    }

    fn finish(self) -> io::Result<Picture> {
        let picture = self.picture.ok_or_else(|| malformed("missing HEVC picture"))?;
        if picture == Picture::HevcIdr && self.parameter_sets != 7 {
            return Err(malformed("HEVC IDR missing VPS, SPS or PPS"));
        }
        Ok(picture)
    }
}

/// Keep the original three- or four-byte start codes. Search for the last
/// byte of a prefix in each input chunk so prefixes may straddle pipe reads.
pub(super) fn annex_b(
    mut stream: impl BufRead,
    mut emit: impl FnMut(Picture, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let mut bytes = Vec::new();
    let mut unit = AccessUnit::default();
    let mut nal_start = None;
    loop {
        let chunk = stream.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let count = chunk.iter().position(|&b| b == 1).map_or(chunk.len(), |i| i + 1);
        if bytes.len() + count > MAX_PACKET + 4 {
            return Err(malformed("HEVC packet exceeds size limit"));
        }
        bytes.extend_from_slice(&chunk[..count]);
        stream.consume(count);
        if !bytes.ends_with(&[0, 0, 1]) {
            continue;
        }

        let prefix = if bytes.ends_with(&[0, 0, 0, 1]) { 4 } else { 3 };
        let end = bytes.len() - prefix;
        let next = *stream.fill_buf()?.first().ok_or_else(|| malformed("dangling HEVC start code"))?;
        if let Some(start) = nal_start {
            unit.nal(bytes.get(start..end).ok_or_else(|| malformed("overlapping HEVC start codes"))?)?;
            if (next >> 1) & 63 == 35 {
                if end > MAX_PACKET {
                    return Err(malformed("HEVC packet exceeds size limit"));
                }
                let trailing = bytes.split_off(end);
                emit(unit.finish()?, bytes)?;
                bytes = trailing;
                unit = AccessUnit::default();
            }
        } else if end != 0 {
            return Err(malformed("garbage before first HEVC start code"));
        }
        nal_start = Some(bytes.len());
    }
    if bytes.len() > MAX_PACKET {
        return Err(malformed("HEVC packet exceeds size limit"));
    }
    let start = nal_start.ok_or_else(|| malformed("missing HEVC start code"))?;
    unit.nal(&bytes[start..])?;
    emit(unit.finish()?, bytes)
}
