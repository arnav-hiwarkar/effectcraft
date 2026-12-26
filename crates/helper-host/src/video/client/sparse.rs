//! Host-side VT uploads. The v1 helper reads a complete picture and writes only
//! output regions. Once acknowledged, each input slot still holds its own bytes.
//! A four-byte period covers flat NV12 and P010 luma and interleaved chroma.

const BLOCK: usize = 16 << 10;
const MAX_RUNS: usize = 8;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Full,
    Auto,
    Scan,
}

impl Mode {
    pub(super) fn from_setting(setting: Option<&std::ffi::OsStr>) -> Self {
        match setting {
            None => Self::Auto,
            Some(v) if v == "auto" => Self::Auto,
            Some(v) if v == "1" => Self::Scan,
            _ => Self::Full,
        }
    }

    pub(super) fn slots(self, count: usize) -> Vec<Slot> {
        if matches!(self, Self::Full) {
            return Vec::new();
        }
        (0..count).map(|_| Slot { screen: matches!(self, Self::Auto), ..Slot::default() }).collect()
    }
}

#[derive(Default)]
pub(super) struct Slot {
    screen: bool,
    patterns: Vec<Option<[u8; 4]>>,
    len: usize,
}

fn pattern(block: &[u8]) -> Option<[u8; 4]> {
    let (head, rest) = block.split_first_chunk::<4>()?;
    // Compare every byte after the prefix with the byte one period earlier.
    // No hash or sampled equality. Even a partial final period must match.
    (rest == &block[..rest.len()]).then_some(*head)
}

// Rejection only. Avoid a full pattern scan on textured footage. Even if
// all probes are flat, each block must still prove every byte independently.
fn likely_flat(bytes: &[u8]) -> bool {
    const PROBES: usize = 16;
    let stride = bytes.len() / (PROBES + 1);
    if stride < 64 {
        return false;
    }
    let mut misses = 0;
    for i in 1..=PROBES {
        let start = stride * i;
        if pattern(&bytes[start..start + 64]).is_none() {
            misses += 1;
            if misses > PROBES / 4 {
                return false;
            }
        }
    }
    true
}

impl Slot {
    pub(super) fn invalidate(&mut self) {
        self.patterns.clear();
        self.len = 0;
    }

    /// Return actual successful write volume. On failure even the first run
    /// may have partially changed the file, so forget all proofs for this slot.
    pub(super) fn write<E>(&mut self, bytes: &[u8], mut send: impl FnMut(usize, &[u8]) -> Result<(), E>) -> Result<usize, E> {
        if self.screen && !likely_flat(bytes) {
            // The full write replaces the slot, even on a partial failure.
            self.invalidate();
            send(0, bytes)?;
            return Ok(bytes.len());
        }
        if self.len != bytes.len() {
            self.invalidate();
            self.patterns.resize(bytes.len().div_ceil(BLOCK), None);
            self.len = bytes.len();
        }

        let mut runs = [(0, 0); MAX_RUNS + 1];
        let mut count = 0usize;
        for (i, (block, old)) in bytes.chunks(BLOCK).zip(&mut self.patterns).enumerate() {
            let new = pattern(block);
            let unchanged = new.is_some() && *old == new;
            *old = new;
            if unchanged {
                continue;
            }
            let start = i * BLOCK;
            let end = start + block.len();
            if count > 0 && runs[count - 1].1 == start {
                runs[count - 1].1 = end;
                continue;
            }
            runs[count] = (start, end);
            count += 1;
            if count > MAX_RUNS {
                // The seven largest clean gaps save the most bytes for
                // eight writes. Bridge the smallest gap, including its
                // unchanged bytes in both the write and the receipt.
                let mut join = 0;
                for j in 1..MAX_RUNS {
                    if runs[j + 1].0 - runs[j].1 < runs[join + 1].0 - runs[join].1 {
                        join = j;
                    }
                }
                runs[join].1 = runs[join + 1].1;
                runs.copy_within(join + 2..count, join + 1);
                count -= 1;
            }
        }
        let mut dirty: usize = runs[..count].iter().map(|&(start, end)| end - start).sum();
        // Require a larger saving before splitting an ordinary export.
        let limit = if self.screen { bytes.len() / 4 } else { bytes.len() - bytes.len() / 4 };
        if dirty > limit {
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
    fn automatic_upload_forgets_old_blocks_when_footage_interrupts_a_title() {
        let mut slots = Mode::from_setting(None).slots(1);
        let slot = &mut slots[0];
        let mut flat = vec![16; 80 * BLOCK];
        let mut file = vec![0; flat.len()];
        upload(slot, &mut file, &flat);
        // The changed byte is outside every density probe.
        flat[BLOCK - 1] += 1;
        let (_, written) = upload(slot, &mut file, &flat);
        assert!(written > 0 && written * 10 < flat.len());
        let dense: Vec<_> = (0..flat.len()).map(|i| i as u8).collect();
        assert_eq!(upload(slot, &mut file, &dense), (1, dense.len()));
        assert_eq!(upload(slot, &mut file, &flat), (1, flat.len()));
        assert!(upload(slot, &mut file, &flat).1 < flat.len());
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
    fn isolated_marks_bridge_only_the_smallest_gaps_and_charge_the_extra_bytes() {
        let mut slots = Mode::Auto.slots(1);
        let slot = &mut slots[0];
        let mut frame = vec![16; 256 * BLOCK + 2];
        let mut file = vec![0; frame.len()];
        upload(slot, &mut file, &frame);
        // Bridge one clean block near the start and two near the end.
        // The last mark also exercises a partial, unprovable final block.
        for block in [0, 2, 25, 50, 75, 100, 160, 200, 253, 256] {
            frame[block * BLOCK] = 88;
        }
        let (writes, volume) = upload(slot, &mut file, &frame);
        assert!(writes <= MAX_RUNS);
        assert_eq!(volume, (9 + 1 + 2) * BLOCK + 2);
        assert!(volume * 10 < frame.len());
        // Replacing all marks must also restore the untouched gaps.
        frame.fill(16);
        assert_eq!(upload(slot, &mut file, &frame), (writes, volume));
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
        upload(&mut slot, &mut file, &next);
    }

    #[test]
    fn fragmented_and_textured_frames_use_one_write_and_never_reuse_unknown_bytes() {
        let mut slot = Slot::default();
        let mut frame = vec![0; BLOCK * (MAX_RUNS + 1) * 2 + 2];
        let mut file = vec![255; frame.len()];
        upload(&mut slot, &mut file, &frame);
        for pair in frame.chunks_exact_mut(2 * BLOCK) {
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
