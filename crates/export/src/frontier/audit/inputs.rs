//! Exact decoder calls from sample zero. A prefix can cover only pictures
//! already returned by those calls, never a delayed picture or a later GOP.
use std::sync::Arc;

use craft_media::isobmff::Track;
use effectcraft_render::memory::MemoryHolder;

use super::{Status, reject};

/// Bound the optional recording separately from the decoder. One allocation
/// set at a time, charged against spare room in the reference allowance.
const MAX_BYTES: usize = 4 << 20;

#[derive(Clone, Copy)]
struct Call {
    size: u32,
    pts: i64,
    emitted: u32,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Prefix {
    pub calls: usize,
    pub displayed: u64,
}

pub(super) struct Inputs {
    config: Vec<u8>,
    calls: Vec<Call>,
    payload: Vec<u8>,
    _charge: Arc<dyn MemoryHolder>,
}

impl Inputs {
    pub(super) fn new(avcc: &[u8], track: &Track, spare: usize) -> Option<Self> {
        Self::bounded(avcc, track.samples.iter().map(|sample| sample.size), spare)
    }

    // Calibration reuses only complete movies. Drop a mismatched layout
    // before reserving again: a larger final shot can still fit the budget
    // even when it would not fit in the previous trial's payload buffer.
    pub(super) fn trial(
        previous: Option<Self>,
        avcc: &[u8],
        calls: impl ExactSizeIterator<Item = (u32, i64)> + Clone,
        spare: usize,
        retain: bool,
    ) -> Option<Self> {
        let count = calls.len();
        if count == 0 {
            return None;
        }
        if let Some(old) = previous.filter(|old| old.len() == count && old.common(avcc, calls.clone()) == count) {
            return Some(old);
        }
        if !retain {
            return None;
        }
        let bytes = calls.map(|(size, _)| size as usize).try_fold(0_usize, usize::checked_add)?;
        Self::reserve(avcc, count, bytes, spare)
    }

    // A large last shot must not disqualify a small, identical prefix. Stop
    // before the first access unit that cannot fit, never retain a fragment.
    fn bounded(avcc: &[u8], sizes: impl Iterator<Item = u32>, spare: usize) -> Option<Self> {
        let overhead = size_of::<Self>() + 128;
        let mut room = spare.min(MAX_BYTES).checked_sub(overhead)?.checked_sub(avcc.len())?;
        let mut count = 0;
        let mut bytes = 0;
        for size in sizes {
            let Some(left) = room.checked_sub(size_of::<Call>()).and_then(|n| n.checked_sub(size as usize)) else { break };
            room = left;
            count += 1;
            bytes += size as usize;
        }
        if count == 0 {
            return None;
        }
        Self::reserve(avcc, count, bytes, spare)
    }

    fn reserve(avcc: &[u8], count: usize, bytes: usize, spare: usize) -> Option<Self> {
        let index = count.checked_mul(size_of::<Call>())?;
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
        if !self.can_append(self.calls.len(), bytes.len()) {
            return Err(reject("preview sample exceeds its checked size"));
        }
        self.calls.push(Call { size: bytes.len() as u32, pts, emitted: 0 });
        self.payload.extend_from_slice(bytes);
        Ok(())
    }

    // A successful audit records decoder returns before flush. Flush can
    // depend on a changed tail and never extends the verified prefix.
    pub(super) fn emitted(&mut self, index: usize, count: usize, prefix: &Prefix) -> Result<(), Status> {
        let call = self.calls.get_mut(index).ok_or_else(|| reject("missing decoder input"))?;
        let count = u32::try_from(count).map_err(|_| reject("too many preview pictures"))?;
        if index < prefix.calls && call.emitted != count {
            return Err(reject("inconsistent preview decoder output delay"));
        }
        call.emitted = count;
        Ok(())
    }

    fn common(&self, avcc: &[u8], calls: impl Iterator<Item = (u32, i64)>) -> usize {
        if self.config != avcc {
            return 0;
        }
        self.calls.iter().map(|c| (c.size, c.pts)).zip(calls).take_while(|(old, new)| old == new).count()
    }

    /// Keep only the leading calls that can be compared in place. Discard
    /// stale bytes even if a later packet happens to have the old shape.
    pub(super) fn trim(mut self, avcc: &[u8], calls: impl Iterator<Item = (u32, i64)>) -> Option<Self> {
        let count = self.common(avcc, calls);
        if count == 0 {
            return None;
        }
        self.calls.truncate(count);
        self.payload.truncate(self.calls.iter().map(|c| c.size as usize).sum());
        Some(self)
    }

    pub(super) fn len(&self) -> usize {
        self.calls.len()
    }

    // Stream all uncovered samples, even when their size grows beyond the
    // previous allocation. After the first miss no later call may fill a gap.
    pub(super) fn can_append(&self, index: usize, bytes: usize) -> bool {
        index == self.calls.len() && index < self.calls.capacity() && bytes <= self.payload.capacity() - self.payload.len()
    }

    /// Only called after retained boundaries and timestamps match. Replace in
    /// place so even a last-byte miss needs neither a second recording nor
    /// a second file read. The old stream is no longer needed on failure.
    pub(super) fn replace(&mut self, mut read: impl FnMut(usize) -> Result<Vec<u8>, Status>) -> Result<Prefix, Status> {
        let mut prefix = Prefix::default();
        let mut rest = self.payload.as_mut_slice();
        for (i, call) in self.calls.iter().enumerate() {
            let bytes = read(i)?;
            let (old, tail) = rest.split_at_mut_checked(call.size as usize).ok_or_else(|| reject("incomplete preview recording"))?;
            if old.len() != bytes.len() {
                return Err(reject("short preview access unit"));
            }
            if prefix.calls == i && &*old == bytes.as_slice() {
                prefix.calls += 1;
                prefix.displayed += u64::from(call.emitted);
            } else {
                old.copy_from_slice(&bytes);
            }
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(reject("extra preview recording data"));
        }
        Ok(prefix)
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
        assert_eq!(inputs.common(&config, calls.into_iter()), 2);
        assert_eq!(inputs.common(&[1, 3], calls.into_iter()), 0);
        assert_eq!(inputs.common(&config, [(1, 1), (4, 0)].into_iter()), 0);
        assert_eq!(inputs.common(&config, [(2, 0), (3, 1)].into_iter()), 0);
        let replay = |i| Ok(if i == 0 { vec![3, 4] } else { vec![5, 6, 7] });
        assert_eq!(inputs.replace(replay).unwrap().calls, 2);
        assert_eq!(inputs.replace(|i| if i == 0 { replay(i) } else { Ok(vec![5, 6, 8]) }).unwrap().calls, 1);
        assert_eq!(inputs.bytes(), &[3, 4, 5, 6, 8]);
        assert_eq!(inputs.replace(|i| if i == 0 { Ok(vec![2, 4]) } else { Ok(vec![5, 6, 8]) }).unwrap().calls, 0);
        assert!(matches!(inputs.replace(|_| Err(Status::Cancelled)), Err(Status::Cancelled)));
        assert!(inputs.replace(|_| Ok(vec![2])).is_err());
    }

    #[test]
    fn a_terminal_read_error_cannot_return_a_partial_match() {
        for middle in [2, 9] {
            let mut inputs = Inputs::reserve(&[1], 3, 3, MAX_BYTES).unwrap();
            for byte in 1..=3 {
                inputs.record(i64::from(byte), &[byte]).unwrap();
            }
            let result = inputs.replace(|i| match i {
                0 => Ok(vec![1]),
                1 => Ok(vec![middle]),
                _ => Err(Status::Failed(crate::io("failed final access unit"))),
            });
            assert!(matches!(result, Err(Status::Failed(crate::ExportError::Io(_)))));
        }
    }

    #[test]
    fn an_identical_call_does_not_cover_its_delayed_picture() {
        let mut inputs = Inputs::reserve(&[1], 4, 4, MAX_BYTES).unwrap();
        for (i, count) in [0, 1, 2, 0].into_iter().enumerate() {
            inputs.record(i as i64, &[i as u8]).unwrap();
            inputs.emitted(i, count, &Prefix::default()).unwrap();
        }
        let prefix = inputs.replace(|i| Ok(vec![if i == 2 { 9 } else { i as u8 }])).unwrap();
        assert_eq!(prefix, Prefix { calls: 2, displayed: 1 });
        assert!(inputs.emitted(0, 1, &prefix).is_err());
        assert!(inputs.emitted(2, 1, &prefix).is_ok());
    }

    #[test]
    fn a_growing_last_trial_can_be_repeated_without_carrying_the_old_tail() {
        let first = [(2, 0), (1, 1)];
        let next = [(2, 0), (4, 1)];
        let mut a = Inputs::trial(None, &[1], first.into_iter(), MAX_BYTES, true).unwrap();
        a.record(0, &[1, 2]).unwrap();
        a.record(1, &[3]).unwrap();
        let mut b = Inputs::trial(Some(a), &[1], next.into_iter(), MAX_BYTES, true).unwrap();
        assert!(b.bytes().is_empty());
        b.record(0, &[1, 2]).unwrap();
        b.record(1, &[3, 4, 5, 6]).unwrap();
        let mut c = Inputs::trial(Some(b), &[1], next.into_iter(), MAX_BYTES, false).unwrap();
        let read = |i| Ok(if i == 0 { vec![1, 2] } else { vec![3, 4, 5, 6] });
        assert_eq!(c.replace(read).unwrap().calls, next.len());
        assert!(Inputs::trial(Some(c), &[1], [(2, 0), (4, 2)].into_iter(), MAX_BYTES, false).is_none());
        assert!(Inputs::trial(None, &[1], [(2, 0), (u32::MAX, 1)].into_iter(), MAX_BYTES, true).is_none());
    }

    #[test]
    fn a_longer_tail_cannot_leave_stale_bytes_or_turn_a_prefix_into_a_duplicate() {
        let mut inputs = Inputs::bounded(&[1], [2, 2, 1].into_iter(), MAX_BYTES).unwrap();
        for i in 0..3 {
            let sample: &[u8] = if i == 2 { &[9] } else { &[3, 4] };
            inputs.record(i as i64, sample).unwrap();
            inputs.emitted(i, 1, &Prefix::default()).unwrap();
        }
        let calls = [(2, 0), (4, 1), (1, 2)];
        let mut inputs = inputs.trim(&[1], calls.into_iter()).unwrap();
        assert_eq!(inputs.bytes(), &[3, 4]);
        let prefix = inputs.replace(|_| Ok(vec![3, 4])).unwrap();
        assert_eq!(prefix.displayed, 1);
        assert!(prefix.calls < calls.len());
        assert!(!inputs.can_append(1, 4));
        assert!(!inputs.can_append(2, 1));
        assert_eq!(inputs.common(&[1], calls.into_iter()), 1);
        assert!(inputs.can_append(1, 3));
        inputs.record(1, &[7, 8, 9]).unwrap();
        assert_eq!(inputs.bytes(), &[3, 4, 7, 8, 9]);
        assert_eq!(inputs.common(&[1], [(2, 0), (3, 2)].into_iter()), 1);
    }

    #[test]
    fn a_recording_never_skips_an_oversized_sample_to_fit_a_later_one() {
        let inputs = Inputs::bounded(&[1], [1, u32::MAX, 1].into_iter(), 1024).unwrap();
        assert!(inputs.can_append(0, 1));
        assert!(!inputs.can_append(0, 2));
        assert!(Inputs::bounded(&[1], [u32::MAX, 1].into_iter(), 1024).is_none());
    }

    #[test]
    fn recording_cannot_grow_past_the_reference_allowance_or_its_own_bound() {
        assert!(Inputs::reserve(&[], 1, 4096, 4096).is_none());
        assert!(Inputs::reserve(&[], 1, MAX_BYTES, usize::MAX).is_none());
        assert!(Inputs::reserve(&[], usize::MAX, 1, usize::MAX).is_none());
    }
}
