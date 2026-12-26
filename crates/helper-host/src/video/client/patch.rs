//! Exact differences in the final tight NV12 or P010 byte stream. Each
//! coalesced run costs a seek on both sides of the exchange. Fall back to
//! the original upload for scattered or dense changes.
const BLOCK: usize = 4096;

pub(super) struct Changes {
    pub spans: Vec<[u32; 2]>,
    pub bytes: u64,
}

pub(super) fn compare(prior: &[u8], next: &[u8]) -> Option<Changes> {
    if prior.len() != next.len() || next.is_empty() || !next.len().is_multiple_of(2) || next.len() > u32::MAX as usize {
        return None;
    }
    let mut changes = Changes { spans: Vec::new(), bytes: 0 };
    if prior.as_ptr() == next.as_ptr() {
        return Some(changes);
    }
    for (i, (a, b)) in prior.chunks(BLOCK).zip(next.chunks(BLOCK)).enumerate() {
        if a == b {
            continue;
        }
        changes.bytes += b.len() as u64;
        if changes.bytes > next.len() as u64 / 4 {
            return None;
        }
        let lo = (i * BLOCK) as u32;
        let hi = lo + b.len() as u32;
        if let Some([_, end]) = changes.spans.last_mut()
            && *end == lo
        {
            *end = hi;
        } else if changes.spans.len() < 128 {
            changes.spans.push([lo, hi]);
        } else {
            return None;
        }
    }
    Some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstructs_both_planes_and_partial_final_block_across_a_one_frame_pulse() {
        for scale in [1, 2] {
            let y = 642 * 360 * scale;
            let original = vec![0; y * 3 / 2];
            let mut pulse = original.clone();
            let last = pulse.len() - 1;
            for offset in [BLOCK - 1, BLOCK, y - 1, y, last] {
                pulse[offset] ^= 64;
            }
            let mut receiver = original.clone();
            for (before, after) in [(&original, &pulse), (&pulse, &original), (&original, &original.clone())] {
                let changes = compare(before, after).unwrap();
                assert_eq!(changes.spans.is_empty(), before == after);
                let mut written = 0;
                for [lo, hi] in changes.spans {
                    let range = lo as usize..hi as usize;
                    receiver[range.clone()].copy_from_slice(&after[range]);
                    written += u64::from(hi - lo);
                }
                assert_eq!(changes.bytes, written);
                assert_eq!(&receiver, after);
            }
        }
    }

    #[test]
    fn refuses_dense_or_excessively_fragmented_changes_and_unequal_lengths() {
        let original = vec![0; BLOCK * 1024];
        let mut next = vec![64; original.len()];
        assert!(compare(&original, &next).is_none());
        next.fill(0);
        for offset in (0..next.len()).step_by(7 * BLOCK) {
            next[offset] = 64;
        }
        assert!(compare(&original, &next).is_none());
        assert!(compare(&original, &original[2..]).is_none());
    }
}
