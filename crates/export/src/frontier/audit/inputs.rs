//! A negative proof only. The same decoder calls on the same references
//! cannot strictly improve any shot. Never use a match to approve a movie.
use std::sync::Arc;

use craft_media::isobmff::Track;
use effectcraft_render::memory::MemoryHolder;

use super::{Status, reject};

/// Bound the optional recording separately from the decoder. One allocation
/// set at a time, charged against spare room in the reference allowance.
const MAX_BYTES: usize = 4 << 20;

pub(super) struct Inputs {
    config: Vec<u8>,
    calls: Vec<(u32, i64)>,
    payload: Vec<u8>,
    _charge: Arc<dyn MemoryHolder>,
}

impl Inputs {
    pub(super) fn new(avcc: &[u8], track: &Track, spare: usize) -> Option<Self> {
        let bytes = track.samples.iter().try_fold(0_usize, |n, sample| n.checked_add(sample.size as usize))?;
        Self::reserve(avcc, track.samples.len(), bytes, spare)
    }

    fn reserve(avcc: &[u8], count: usize, bytes: usize, spare: usize) -> Option<Self> {
        let index = count.checked_mul(size_of::<(u32, i64)>())?;
        let total = bytes.checked_add(index)?.checked_add(avcc.len())?.checked_add(size_of::<Self>() + 128)?;
        if total > spare.min(MAX_BYTES) {
            return None;
        }
        let charge = crate::reuse::Reservation::admit(total, Some(spare))?;
        let mut config = Vec::new();
        config.try_reserve_exact(avcc.len()).ok()?;
        config.extend_from_slice(avcc);
        let mut calls = Vec::new();
        calls.try_reserve_exact(count).ok()?;
        let mut payload = Vec::new();
        payload.try_reserve_exact(bytes).ok()?;
        if config.capacity() > avcc.len() || calls.capacity() > count || payload.capacity() > bytes {
            return None;
        }
        Some(Self { config, calls, payload, _charge: charge })
    }

    pub(super) fn record(&mut self, pts: i64, bytes: &[u8]) -> Result<(), Status> {
        if self.calls.len() == self.calls.capacity() || bytes.len() > self.payload.capacity() - self.payload.len() {
            return Err(reject("preview sample exceeds its checked size"));
        }
        self.calls.push((bytes.len() as u32, pts));
        self.payload.extend_from_slice(bytes);
        Ok(())
    }

    pub(super) fn matches(&self, avcc: &[u8], calls: impl Iterator<Item = (u32, i64)>) -> bool {
        self.config == avcc && self.calls.iter().copied().eq(calls)
    }

    /// Only called after all boundaries and timestamps match. Replace in
    /// place so even a last-byte miss needs neither a second recording nor
    /// a second file read. The old stream is no longer needed on failure.
    pub(super) fn replace(&mut self, mut read: impl FnMut(usize) -> Result<Vec<u8>, Status>) -> Result<bool, Status> {
        let mut same = true;
        let mut rest = self.payload.as_mut_slice();
        for (i, &(size, _)) in self.calls.iter().enumerate() {
            let bytes = read(i)?;
            let (old, tail) = rest.split_at_mut_checked(size as usize).ok_or_else(|| reject("incomplete preview recording"))?;
            if old.len() != bytes.len() {
                return Err(reject("short preview access unit"));
            }
            if !same || &*old != bytes.as_slice() {
                same = false;
                old.copy_from_slice(&bytes);
            }
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(reject("extra preview recording data"));
        }
        Ok(same)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matching_suffix_or_one_different_decoder_call_is_not_a_repeat() {
        let config = [1, 2];
        let mut inputs = Inputs::reserve(&config, 2, 5, MAX_BYTES).unwrap();
        inputs.record(1, &[3, 4]).unwrap();
        inputs.record(0, &[5, 6, 7]).unwrap();
        let calls = [(2, 1), (3, 0)];
        assert!(inputs.matches(&config, calls.into_iter()));
        assert!(!inputs.matches(&[1, 3], calls.into_iter()));
        assert!(!inputs.matches(&config, [(1, 1), (4, 0)].into_iter()));
        assert!(!inputs.matches(&config, [(2, 0), (3, 1)].into_iter()));
        let replay = |i| Ok(if i == 0 { vec![3, 4] } else { vec![5, 6, 7] });
        assert!(inputs.replace(replay).unwrap());
        assert!(!inputs.replace(|i| if i == 0 { replay(i) } else { Ok(vec![5, 6, 8]) }).unwrap());
        assert_eq!(inputs.bytes(), &[3, 4, 5, 6, 8]);
        assert!(!inputs.replace(|i| if i == 0 { Ok(vec![2, 4]) } else { Ok(vec![5, 6, 8]) }).unwrap());
        assert!(matches!(inputs.replace(|_| Err(Status::Cancelled)), Err(Status::Cancelled)));
        assert!(inputs.replace(|_| Ok(vec![2])).is_err());
    }

    #[test]
    fn recording_cannot_grow_past_the_reference_allowance_or_its_own_bound() {
        assert!(Inputs::reserve(&[], 1, 4096, 4096).is_none());
        assert!(Inputs::reserve(&[], 1, MAX_BYTES, usize::MAX).is_none());
        assert!(Inputs::reserve(&[], usize::MAX, 1, usize::MAX).is_none());
    }
}
