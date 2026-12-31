//! Host-only VT trial. The v1 helper reads a complete picture and writes only
//! output regions. Once acknowledged, each input slot still holds its own bytes.
//! A four-byte period covers flat NV12 and P010 luma and interleaved chroma.

const BLOCK: usize = 16 << 10;
const MAX_RUNS: usize = 8;

#[derive(Default)]
pub(super) struct Slot {
    patterns: Vec<Option<[u8; 4]>>,
    len: usize,
}

pub(super) fn pattern(block: &[u8]) -> Option<[u8; 4]> {
    let (head, rest) = block.split_first_chunk::<4>()?;
    // Compare every byte after the prefix with the byte one period earlier.
    // No hash or sampled equality. Even a partial final period must match.
    (rest == &block[..rest.len()]).then_some(*head)
}

impl Slot {
    /// Unknown blocks are never equality evidence, even against other
    /// unknown blocks. Reject those before scanning a fresh mapping.
    pub(super) fn proves(&self, bytes: &[u8]) -> bool {
        self.len != 0
            && self.len == bytes.len()
            && self.patterns.len() == bytes.len().div_ceil(BLOCK)
            && self.patterns.iter().all(Option::is_some)
            && self.patterns.iter().zip(bytes.chunks(BLOCK)).all(|(old, block)| *old == pattern(block))
    }

    pub(super) fn invalidate(&mut self) {
        self.patterns.clear();
        self.len = 0;
    }

    /// Return actual successful write volume. On failure even the first run
    /// may have partially changed the file, so forget all proofs for this slot.
    pub(super) fn write<E>(&mut self, bytes: &[u8], mut send: impl FnMut(usize, &[u8]) -> Result<(), E>) -> Result<usize, E> {
        if self.len != bytes.len() {
            self.invalidate();
            self.patterns.resize(bytes.len().div_ceil(BLOCK), None);
            self.len = bytes.len();
        }

        let mut runs = [(0, 0); MAX_RUNS];
        let mut count = 0usize;
        let mut fragmented = false;
        let mut dirty = 0;
        for (i, (block, old)) in bytes.chunks(BLOCK).zip(&mut self.patterns).enumerate() {
            let new = pattern(block);
            let unchanged = new.is_some() && *old == new;
            *old = new;
            if unchanged {
                continue;
            }
            let start = i * BLOCK;
            let end = start + block.len();
            dirty += block.len();
            if count > 0 && runs[count - 1].1 == start {
                runs[count - 1].1 = end;
            } else if count < MAX_RUNS {
                runs[count] = (start, end);
                count += 1;
            } else {
                // Too fragmented. Still learn every pattern for the next use.
                fragmented = true;
            }
        }
        // One sequential write if we cannot avoid at least a quarter of it.
        if fragmented || dirty > bytes.len() - bytes.len() / 4 {
            runs[0] = (0, bytes.len());
            count = 1;
            dirty = bytes.len();
        }
        for &(start, end) in &runs[..count] {
            if let Err(error) = send(start, &bytes[start..end]) {
                self.invalidate();
                return Err(error);
            }
        }
        Ok(dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(slot: &mut Slot, file: &mut [u8], frame: &[u8]) -> (usize, usize) {
        let mut writes = 0;
        let mut volume = 0;
        let reported = slot
            .write(frame, |at, data| {
                writes += 1;
                volume += data.len();
                file[at..at + data.len()].copy_from_slice(data);
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(file, frame);
        assert_eq!(reported, volume);
        (writes, volume)
    }

    #[test]
    fn two_slots_reconstruct_moving_marks_and_last_chroma_word() {
        for ten in [false, true] {
            let pixels = 1282 * 722;
            let y = if ten { [0, 16, 0, 16] } else { [16; 4] };
            let uv = if ten { [64, 128, 192, 126] } else { [129, 127, 129, 127] };
            let luma = pixels * if ten { 2 } else { 1 };
            let mut frame = y.repeat(luma / 4);
            frame.extend(uv.into_iter().cycle().take(luma / 2));
            let mut slots = [Slot::default(), Slot::default()];
            let mut files = [vec![0; frame.len()], vec![0; frame.len()]];
            for i in 0..10 {
                let slot = i % 2;
                let mut next = frame.clone();
                let at = [0, BLOCK - 2, BLOCK, luma - 2, luma, frame.len() - 2][i % 6];
                next[at] ^= if ten { 64 } else { 1 };
                let (_, written) = upload(&mut slots[slot], &mut files[slot], &next);
                if i >= 2 {
                    assert!(written * 10 < next.len());
                }
            }
            // A planar write can replace everything in just one slot.
            files[0].fill(255);
            slots[0].invalidate();
            upload(&mut slots[0], &mut files[0], &frame);
            assert!(upload(&mut slots[1], &mut files[1], &frame).1 < frame.len());
        }
    }

    #[test]
    fn proof_requires_every_luma_and_chroma_byte_even_in_a_partial_block() {
        let mut slot = Slot::default();
        let mut surface = [0, 16, 0, 16].repeat(BLOCK / 2);
        surface.extend([64, 128, 192, 126].repeat(37));
        let mut file = vec![0; surface.len()];
        upload(&mut slot, &mut file, &surface);
        assert!(slot.proves(&surface.clone()));
        assert!(!slot.proves(&surface[..surface.len() - 4]));
        for i in [0, BLOCK - 1, BLOCK, 2 * BLOCK, surface.len() - 1] {
            surface[i] ^= 64;
            assert!(!slot.proves(&surface));
            surface[i] ^= 64;
        }
        surface[BLOCK + 7] ^= 64;
        upload(&mut slot, &mut file, &surface);
        assert!(!slot.proves(&surface));
        slot.invalidate();
        assert!(!slot.proves(&surface));
    }

    #[test]
    fn a_partial_second_write_cannot_leave_a_false_proof_on_retry() {
        let mut slot = Slot::default();
        let old = vec![16; BLOCK * 10];
        let mut file = vec![0; old.len()];
        upload(&mut slot, &mut file, &old);
        let mut next = old.clone();
        next[..BLOCK].fill(20);
        next[3 * BLOCK..4 * BLOCK].fill(30);
        let result = slot.write(&next, |at, bytes| {
            if at == 0 {
                file[..bytes.len()].copy_from_slice(bytes);
                return Ok(());
            }
            file[at] = bytes[0];
            Err("short write")
        });
        assert!(result.is_err());
        assert_ne!(file, next);
        assert!(!slot.proves(&next));
        assert!(!slot.proves(&old));
        upload(&mut slot, &mut file, &next);
    }

    #[test]
    fn fragmented_and_textured_frames_use_one_write_and_never_reuse_unknown_bytes() {
        let mut slot = Slot::default();
        let mut frame = vec![0; BLOCK * (MAX_RUNS + 1) * 2 + 2];
        let mut file = vec![255; frame.len()];
        upload(&mut slot, &mut file, &frame);
        for pair in frame.as_chunks_mut::<{ 2 * BLOCK }>().0.iter_mut() {
            pair[BLOCK - 1] = 1;
        }
        assert_eq!(upload(&mut slot, &mut file, &frame).0, 1);
        for block in frame.chunks_mut(BLOCK) {
            block[0] = 2;
        }
        upload(&mut slot, &mut file, &frame);
        for block in frame.chunks_mut(BLOCK) {
            block[1] = 3;
        }
        assert_eq!(upload(&mut slot, &mut file, &frame), (1, frame.len()));
    }
}
