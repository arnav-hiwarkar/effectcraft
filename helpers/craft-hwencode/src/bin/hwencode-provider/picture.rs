//! Exchange slots contain tightly packed planar Y, U, V. Only the encoder
//! pipe consumes semiplanar NV12 or P010. Strides and offsets are in bytes.
use std::fs::File;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use super::windows::FileExt;

use super::{Open, Result, invalid};

pub(super) struct Picture {
    pub bytes: Vec<u8>,
    chroma: Vec<u8>,
    ten: bool,
}

impl Picture {
    pub fn black(p: &Open) -> Self {
        let len = p.picture_len() as usize;
        let ten = p.bit_depth == 10;
        let mut bytes = vec![0; len];
        // P010 black and neutral chroma are 64 and 512 in bits 15..6.
        let (y, uv) = bytes.split_at_mut(len * 2 / 3);
        for (plane, code) in [(y, 16), (uv, 128)] {
            if ten {
                plane.iter_mut().skip(1).step_by(2).for_each(|b| *b = code);
            } else {
                plane.fill(code);
            }
        }
        Self { bytes, chroma: vec![0; len / 3], ten }
    }

    pub fn read(&mut self, file: &File, offset: u64) -> Result<()> {
        let (y, uv) = self.bytes.split_at_mut(self.chroma.len() * 2);
        file.read_exact_at(y, offset)?;
        file.read_exact_at(&mut self.chroma, offset + y.len() as u64)?;
        pack(y, &self.chroma, uv, self.ten)
    }
}

fn p010(word: &[u8]) -> Result<[u8; 2]> {
    let code = u16::from_le_bytes([word[0], word[1]]);
    if code > 1023 {
        return Err(invalid("expected low-aligned ten-bit samples"));
    }
    Ok((code << 6).to_le_bytes())
}

fn pack(y: &mut [u8], chroma: &[u8], uv: &mut [u8], ten: bool) -> Result<()> {
    let (u, v) = chroma.split_at(chroma.len() / 2);
    if ten {
        for word in y.chunks_exact_mut(2) {
            let shifted = p010(word)?;
            word.copy_from_slice(&shifted);
        }
        for ((dst, u), v) in uv.chunks_exact_mut(4).zip(u.chunks_exact(2)).zip(v.chunks_exact(2)) {
            dst[..2].copy_from_slice(&p010(u)?);
            dst[2..].copy_from_slice(&p010(v)?);
        }
    } else {
        for ((dst, &u), &v) in uv.chunks_exact_mut(2).zip(u).zip(v) {
            dst.copy_from_slice(&[u, v]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p010_preserves_low_bits_and_interleaves_u_first() {
        let mut y = [1, 0, 255, 3, 0, 1, 0, 0];
        let mut uv = [0; 8];
        pack(&mut y, &[1, 2, 2, 0, 3, 0, 4, 0], &mut uv, true).unwrap();
        assert_eq!(y, [64, 0, 192, 255, 0, 64, 0, 0]);
        assert_eq!(uv, [64, 128, 192, 0, 128, 0, 0, 1]);
        assert!(pack(&mut [0, 4], &[0; 4], &mut uv, true).is_err());
        assert!(pack(&mut [0, 0], &[0, 0, 0, 4], &mut uv, true).is_err());
    }

    #[test]
    fn nv12_preserves_luma_and_chroma_order() {
        let mut y = [1, 2, 3, 4];
        let mut uv = [0; 4];
        pack(&mut y, &[5, 6, 7, 8], &mut uv, false).unwrap();
        assert_eq!(y, [1, 2, 3, 4]);
        assert_eq!(uv, [5, 7, 6, 8]);
    }
}
