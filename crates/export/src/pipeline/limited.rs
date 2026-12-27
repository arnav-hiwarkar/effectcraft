//! Limited-range guards for accelerator NV12 and Main10 output. A block reduction
//! permits independent lane comparisons while bounding work on invalid data.

const BLOCK_WORDS: usize = 4096;
const LUMA_MAX: u16 = 940;
const CHROMA_MAX: u16 = 960;

fn aligned_plane(bytes: &[u8], max: u16) -> bool {
    let (words, tail) = bytes.as_chunks::<2>();
    let allowed = (64_u16 << 6)..=(max << 6);
    tail.is_empty()
        && words.chunks(BLOCK_WORDS).all(|block| {
            let mut invalid = 0_u16;
            for &word in block {
                let raw = u16::from_le_bytes(word);
                // Compare in the stored domain. OR preserves any nonzero
                // padding bit even if all high bits represent legal codes.
                invalid |= raw & 63;
                invalid |= u16::from(!allowed.contains(&raw));
            }
            invalid == 0
        })
}

fn planar_plane(codes: &[u16], max: u16) -> bool {
    codes.chunks(BLOCK_WORDS).all(|block| {
        let mut invalid = 0_u16;
        for &code in block {
            invalid |= u16::from(!(64..=max).contains(&code));
        }
        invalid == 0
    })
}

// The planar pressure fallback must preserve both NV12 range limits.
fn byte_plane(bytes: &[u8], max: u8) -> bool {
    bytes.chunks(BLOCK_WORDS).all(|block| {
        let mut invalid = 0_u8;
        for &code in block {
            invalid |= u8::from(!(16..=max).contains(&code));
        }
        invalid == 0
    })
}

pub(super) fn nv12(y: &[u8], uv: &[u8]) -> bool {
    byte_plane(y, 235) && byte_plane(uv, 240)
}

pub(super) fn planar8(y: &[u8], u: &[u8], v: &[u8]) -> bool {
    byte_plane(y, 235) && byte_plane(u, 240) && byte_plane(v, 240)
}

pub(super) fn p010(y: &[u8], uv: &[u8]) -> bool {
    aligned_plane(y, LUMA_MAX) && aligned_plane(uv, CHROMA_MAX)
}

pub(super) fn planar(y: &[u16], u: &[u16], v: &[u16]) -> bool {
    planar_plane(y, LUMA_MAX) && planar_plane(u, CHROMA_MAX) && planar_plane(v, CHROMA_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_matches_the_scalar_range_and_alignment_rules() {
        for max in [940, 960] {
            let mut packed = [0_u8, 128].repeat(17);
            let mut plain = [512; 17];
            for raw in 0..=u16::MAX {
                let lane = usize::from(raw) % plain.len();
                packed[2 * lane..2 * lane + 2].copy_from_slice(&raw.to_le_bytes());
                plain[lane] = raw;
                assert_eq!(aligned_plane(&packed, max), raw & 63 == 0 && (64..=max).contains(&(raw >> 6)));
                assert_eq!(planar_plane(&plain, max), (64..=max).contains(&raw));
                packed[2 * lane..2 * lane + 2].copy_from_slice(&[0, 128]);
                plain[lane] = 512;
            }
        }
    }

    #[test]
    fn reject_one_bad_code_at_a_block_seam_or_in_a_short_unaligned_tail() {
        let count = BLOCK_WORDS * 2 + 3;
        let mut bytes = vec![0xa5];
        bytes.extend([0, 128].repeat(count));
        let mut words = vec![512; count];
        for i in [BLOCK_WORDS - 1, BLOCK_WORDS, count - 1] {
            let offset = 1 + 2 * i;
            bytes[offset] = 1;
            words[i] = 63;
            assert!(!p010(&bytes[1..], &[0, 128]));
            assert!(!p010(&[0, 128], &bytes[1..]));
            assert!(!planar(&[512], &[512], &words));
            bytes[offset] = 0;
            words[i] = 512;
        }
        assert!(p010(&bytes[1..], &[0, 128]));
        assert!(!p010(&bytes[1..], &[0]));
        assert!(planar(&words, &words, &words));
    }
}
