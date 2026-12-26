//! tee emits framecrc first, then the corresponding Annex B bytes. Pair
//! by size and checksum, never by pipe read boundaries or apparent AUDs.
use std::io::{BufRead, Read};

use super::{Result, invalid};

const MAX_PACKET: usize = 4 << 20;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Packet {
    pub bytes: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
}

pub(super) struct Packets<M, B> {
    meta: M,
    bytes: B,
    index: i64,
    reorder: bool,
}

impl<M: BufRead, B: Read> Packets<M, B> {
    pub fn new(meta: M, bytes: B, reorder: bool) -> Self {
        Self { meta, bytes, index: 0, reorder }
    }

    pub fn next(&mut self, size: [u32; 2], rate: [u32; 2], expected: &str) -> Result<Option<Packet>> {
        let mut tb = false;
        let mut codec = false;
        let mut dimensions = false;
        for _ in 0..32 {
            let mut line = String::new();
            if self.meta.by_ref().take(4097).read_line(&mut line)? == 0 {
                if self.bytes.read(&mut [0])? != 0 {
                    return Err(invalid("unframed encoder output"));
                }
                return Ok(None);
            }
            if line.len() > 4096 || !line.ends_with('\n') {
                return Err(invalid("oversized or truncated packet metadata"));
            }
            if line.starts_with('#') && self.index == 0 {
                if let Some(value) = line.strip_prefix("#tb 0:") {
                    let (n, d) = value.trim().split_once('/').ok_or_else(|| invalid("missing time base"))?;
                    let (n, d) = (number(n)?, number(d)?);
                    if tb || n == 0 || d == 0 || u128::from(n) * u128::from(rate[0]) != u128::from(d) * u128::from(rate[1]) {
                        return Err(invalid("wrong packet time base"));
                    }
                    tb = true;
                } else if let Some(value) = line.strip_prefix("#codec_id 0:") {
                    if codec || value.trim() != expected {
                        return Err(invalid("unexpected packet codec"));
                    }
                    codec = true;
                } else if let Some(value) = line.strip_prefix("#dimensions 0:") {
                    if dimensions || value.trim() != format!("{}x{}", size[0], size[1]) {
                        return Err(invalid("unexpected packet dimensions"));
                    }
                    dimensions = true;
                }
                continue;
            }
            if self.index == 0 && !(tb && codec && dimensions) {
                return Err(invalid("incomplete framecrc header"));
            }
            let (len, checksum, pts, dts) = descriptor(&line, self.index, self.reorder)?;
            let mut packet = vec![0; len];
            self.bytes.read_exact(&mut packet)?;
            if adler(&packet) != checksum {
                return Err(invalid("packet payload disagrees with metadata"));
            }
            self.index = self.index.checked_add(1).ok_or_else(|| invalid("too many pictures"))?;
            return Ok(Some(Packet { bytes: packet, pts, dts }));
        }
        Err(invalid("too many metadata lines"))
    }
}

fn number(field: &str) -> Result<u64> {
    field.trim().parse().map_err(|_| invalid("invalid packet metadata"))
}

fn descriptor(line: &str, index: i64, reorder: bool) -> Result<(usize, u32, i64, i64)> {
    let mut fields = line.split(',').map(str::trim);
    let mut read = || fields.next().unwrap_or_default().parse::<i64>().map_err(|_| invalid("invalid packet metadata"));
    let (stream, dts, pts, duration) = (read()?, read()?, read()?, read()?);
    let lead = i64::from(reorder);
    if stream != 0 || dts != index - lead || pts < 0 || pts.abs_diff(index) > lead as u64 || duration != 1 {
        return Err(invalid("missing or mistimed packet"));
    }
    let len = number(fields.next().unwrap_or_default())?;
    if !(1..=MAX_PACKET as u64).contains(&len) {
        return Err(invalid("invalid packet size"));
    }
    let hex = fields.next().and_then(|f| f.strip_prefix("0x")).ok_or_else(|| invalid("missing packet checksum"))?;
    let sum = u32::from_str_radix(hex, 16).map_err(|_| invalid("invalid packet checksum"))?;
    // Additional fields can contain per-packet side-data lengths. Fail on
    // corrupt, discarded or unknown flags. The NAL itself determines IDR.
    for field in fields {
        if field.starts_with("F=") && !matches!(field, "F=0x0" | "F=0x1") {
            return Err(invalid("unsupported packet flags"));
        }
    }
    Ok((len as usize, sum, pts, dts))
}

// The framecrc muxer starts both Adler accumulators at zero.
fn adler(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (0u32, 0u32);
    for chunk in bytes.chunks(4096) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_dts_and_duplicate_pts_are_not_relabelled() {
        assert!(descriptor("0,0,1,1,4,0x00000000", 1, false).is_err());
        assert!(descriptor("0,1,0,1,4,0x00000000", 1, false).is_err());
        assert!(descriptor("0,1,1,1,4294967296,0x00000000", 1, false).is_err());
    }

    #[test]
    fn signed_decode_lead_survives_the_checksum_pairing() {
        let meta = b"#tb 0: 1001/30000\n#codec_id 0: h264\n#dimensions 0: 128x128\n0,-1,0,1,3,0x000a0006\n";
        let mut p = Packets::new(&meta[..], &[1, 2, 3][..], true);
        let packet = p.next([128, 128], [30000, 1001], "h264").unwrap().unwrap();
        assert_eq!((packet.pts, packet.dts), (0, -1));
        assert!(descriptor("0,1,2,1,4,0x0", 1, true).is_err());
        assert!(descriptor("0,0,3,1,4,0x0", 1, true).is_err());
    }

    #[test]
    fn metadata_must_cover_both_pipes_exactly() {
        let header = "#tb 0: 1001/30000\n#codec_id 0: h264\n#dimensions 0: 128x128\n";
        let meta = format!("{header}0,0,0,1,3,0x000a0006\n");
        let next = |p: &mut Packets<&[u8], &[u8]>| p.next([128, 128], [30000, 1001], "h264");
        for bad in [&[1u8, 2][..], &[1, 2, 4]] {
            assert!(next(&mut Packets::new(meta.as_bytes(), bad, false)).is_err());
        }
        let mut p = Packets::new(meta.as_bytes(), &[1, 2, 3, 4][..], false);
        assert_eq!(next(&mut p).unwrap(), Some(Packet { bytes: vec![1, 2, 3], pts: 0, dts: 0 }));
        assert!(next(&mut p).is_err());
    }

    #[test]
    fn codec_must_match_the_negotiated_stream() {
        let meta = b"#tb 0: 1/30
#codec_id 0: hevc
#dimensions 0: 128x128
0,0,0,1,3,0x000a0006
";
        let packets = || Packets::new(&meta[..], &[1, 2, 3][..], false);
        assert!(packets().next([128, 128], [30, 1], "h264").is_err());
        assert_eq!(packets().next([128, 128], [30, 1], "hevc").unwrap(), Some(Packet { bytes: vec![1, 2, 3], pts: 0, dts: 0 }));
    }
}
