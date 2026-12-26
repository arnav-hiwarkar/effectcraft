//! Wire pictures use three tightly packed planes. CoreVideo has two planes,
//! independently pitched, with high-aligned codes for video-range x420.
use crate::rate::{VtCodec, VtConfig};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub struct Picture {
    width: usize,
    height: usize,
    ten_bit: bool,
}

impl From<VtConfig> for Picture {
    fn from(config: VtConfig) -> Self {
        // VtConfig bounds both even dimensions by MAX_SIDE (8192).
        Self {
            width: config.width as usize,
            height: config.height as usize,
            ten_bit: config.codec == VtCodec::HevcMain10,
        }
    }
}

impl Picture {
    fn row_bytes(self) -> usize {
        self.width * if self.ten_bit { 2 } else { 1 }
    }

    pub fn wire_bytes(self) -> usize {
        self.row_bytes() * self.height * 3 / 2
    }

    // The protocol gives sizes in samples, strides and lengths in bytes.
    // Validate every field before doing a single contiguous read of the slot.
    pub fn validate_planes(self, planes: &Value, offset: u64) -> Result<(), String> {
        let planes = planes.as_array().filter(|p| p.len() == 3).ok_or("expected Y, U, V planes")?;
        let mut at = offset;
        for (i, plane) in planes.iter().enumerate() {
            let scale = if i == 0 { 1 } else { 2 };
            let (w, h) = (self.width / scale, self.height / scale);
            let stride = self.row_bytes() / scale;
            let len = (stride * h) as u64;
            if plane["offset"].as_u64() != Some(at)
                || plane["size"] != json!([w, h])
                || plane["stride"].as_u64() != Some(stride as u64)
                || plane["len"].as_u64() != Some(len)
            {
                return Err(format!("expected plane {i} at byte {at}, {w}x{h} with {stride} bytes per row"));
            }
            at = at.checked_add(len).ok_or("input plane offset overflow")?;
        }
        Ok(())
    }

    pub fn grey(self) -> Vec<u8> {
        let y_end = self.row_bytes() * self.height;
        let mut data = vec![0; self.wire_bytes()];
        if self.ten_bit {
            let (y, uv) = data.split_at_mut(y_end);
            for (plane, code) in [(y, 504u16), (uv, 512u16)] {
                for word in plane.chunks_exact_mut(2) {
                    word.copy_from_slice(&code.to_le_bytes());
                }
            }
        } else {
            data[..y_end].fill(126);
            data[y_end..].fill(128);
        }
        data
    }

    /// Validate the mapping before constructing a Rust slice from the plane pointer.
    pub fn span(self, index: usize, width: usize, height: usize, stride: usize) -> Result<usize, String> {
        let scale = match index {
            0 => 1,
            1 => 2,
            _ => return Err("unexpected CoreVideo plane".into()),
        };
        if width != self.width / scale || height != self.height / scale || stride < self.row_bytes()
            || (self.ten_bit && !stride.is_multiple_of(2))
        {
            return Err(format!("unexpected CoreVideo plane {index} geometry or byte stride"));
        }
        stride.checked_mul(height).filter(|&n| n <= isize::MAX as usize).ok_or_else(|| "CoreVideo plane size overflow".into())
    }

    pub fn pack(self, index: usize, stride: usize, dst: &mut [u8], input: &[u8]) -> Result<(), String> {
        let row = self.row_bytes();
        let rows = if index == 0 { self.height } else { self.height / 2 };
        if index > 1 || stride < row || stride.checked_mul(rows) != Some(dst.len()) || input.len() != self.wire_bytes() {
            return Err("incorrect source or destination plane length".into());
        }
        let (y, uv) = input.split_at(row * self.height);
        if index == 0 {
            for (out, src) in dst.chunks_exact_mut(stride).zip(y.chunks_exact(row)) {
                if self.ten_bit {
                    for (word, sample) in out[..row].as_chunks_mut::<2>().0.iter_mut().zip(src.as_chunks::<2>().0) {
                        *word = p010(*sample)?;
                    }
                } else {
                    out[..row].copy_from_slice(src);
                }
            }
        } else {
            let (u, v) = uv.split_at(uv.len() / 2);
            for ((out, cb), cr) in dst.chunks_exact_mut(stride).zip(u.chunks_exact(row / 2)).zip(v.chunks_exact(row / 2)) {
                if self.ten_bit {
                    for ((pair, u), v) in out[..row].as_chunks_mut::<4>().0.iter_mut().zip(cb.as_chunks::<2>().0).zip(cr.as_chunks::<2>().0) {
                        pair[..2].copy_from_slice(&p010(*u)?);
                        pair[2..].copy_from_slice(&p010(*v)?);
                    }
                } else {
                    for ((pair, &u), &v) in out[..row].as_chunks_mut::<2>().0.iter_mut().zip(cb).zip(cr) {
                        *pair = [u, v];
                    }
                }
            }
        }
        Ok(())
    }
}

fn p010(sample: [u8; 2]) -> Result<[u8; 2], String> {
    let code = u16::from_le_bytes(sample);
    if code > 1023 {
        return Err("expected a low-aligned ten-bit input sample".into());
    }
    Ok((code << 6).to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN: Picture = Picture { width: 4, height: 4, ten_bit: true };

    #[test]
    fn p010_preserves_low_bits_chroma_order_and_independent_row_padding() {
        let y = [0u16, 1, 2, 3, 63, 64, 65, 66, 255, 256, 257, 511, 512, 940, 960, 1023];
        let u = [511u16, 512, 513, 514];
        let v = [960u16, 941, 129, 64];
        let wire: Vec<_> = y.into_iter().chain(u).chain(v).flat_map(u16::to_le_bytes).collect();
        let mut luma = vec![0xa5; TEN.span(0, 4, 4, 10).unwrap()];
        let mut chroma = vec![0xa5; TEN.span(1, 2, 2, 14).unwrap()];
        TEN.pack(0, 10, &mut luma, &wire).unwrap();
        TEN.pack(1, 14, &mut chroma, &wire).unwrap();
        let codes = |data: &[u8], stride| {
            let mut out = Vec::new();
            for row in data.chunks_exact(stride) {
                assert!(row[8..].iter().all(|&byte| byte == 0xa5));
                for word in row[..8].as_chunks::<2>().0 {
                    let value = u16::from_le_bytes(*word);
                    assert_eq!(value & 63, 0);
                    out.push(value >> 6);
                }
            }
            out
        };
        assert_eq!(codes(&luma, 10), y);
        assert_eq!(codes(&chroma, 14), [u[0], v[0], u[1], v[1], u[2], v[2], u[3], v[3]]);
    }

    #[test]
    fn rejects_out_of_range_codes_in_any_plane_and_unsafe_mappings() {
        for (index, byte) in [(0, 30), (1, 38), (1, 46)] {
            let mut bad = TEN.grey();
            bad[byte..byte + 2].copy_from_slice(&1024u16.to_le_bytes());
            let mut dst = vec![0; if index == 0 { 32 } else { 16 }];
            assert!(TEN.pack(index, 8, &mut dst, &bad).is_err());
        }
        for stride in [0, 4, 7, 9, usize::MAX - 1, isize::MAX as usize / 2 + 1] {
            assert!(TEN.span(0, 4, 4, stride).is_err());
            assert!(TEN.span(1, 2, 2, stride).is_err());
        }
        assert!(TEN.span(1, 4, 2, 8).is_err());
        assert!(TEN.span(0, 4, 3, 8).is_err());
        assert!(TEN.pack(1, 8, &mut [0; 15], &TEN.grey()).is_err());
        assert!(TEN.pack(0, 8, &mut [0; 32], &TEN.grey()[1..]).is_err());
    }

    #[test]
    fn wire_strides_count_bytes_and_planes_cannot_escape_the_slot() {
        let planes = json!([
            {"offset": 64, "size": [4,4], "stride": 8, "len": 32},
            {"offset": 96, "size": [2,2], "stride": 4, "len": 8},
            {"offset": 104, "size": [2,2], "stride": 4, "len": 8}
        ]);
        assert!(TEN.validate_planes(&planes, 64).is_ok());
        assert!(TEN.validate_planes(&planes, 0).is_err());
        for (i, field, value) in [(0usize, "stride", 4), (1, "stride", 2), (1, "len", 4), (2, "offset", 96), (2, "len", 9)] {
            let mut bad = planes.clone();
            bad[i][field] = json!(value);
            assert!(TEN.validate_planes(&bad, 64).is_err());
        }
        let mut overflow = planes;
        overflow[0]["offset"] = json!(u64::MAX);
        assert!(TEN.validate_planes(&overflow, u64::MAX).is_err());
    }

    #[test]
    fn nv12_retains_eight_bit_codes_and_interleaves_uv() {
        let picture = Picture { width: 4, height: 2, ten_bit: false };
        let input = [16, 17, 18, 19, 235, 234, 233, 232, 20, 21, 220, 221];
        let (mut y, mut uv) = ([0; 10], [0; 6]);
        picture.pack(0, 5, &mut y, &input).unwrap();
        picture.pack(1, 6, &mut uv, &input).unwrap();
        assert_eq!(y, [16, 17, 18, 19, 0, 235, 234, 233, 232, 0]);
        assert_eq!(uv, [20, 220, 21, 221, 0, 0]);
    }
}
