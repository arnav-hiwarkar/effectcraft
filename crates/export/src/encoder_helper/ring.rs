//! Ownership metadata only. The caller provides the shared memory and synchronization.
//! A v1 Frame echoes (slot, pts). Strictly increasing input PTS makes that pair unique
//! for the lifetime of the connection without adding a generation field on the wire.

use std::io;

use super::wire::MAX_SLOTS;
use super::{Av1Config, Message, invalid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Free,
    Reserved(i64),
    Submitted(i64),
}

#[derive(Debug)]
pub struct Ring {
    slots: Vec<Slot>,
    slot_bytes: usize,
    last_pts: Option<i64>,
}

/// Tightly packed Y/U/V. Bound sizes to 32-bit byte offsets even on a 64-bit host
/// so a layout cannot silently wrap on a narrower peer.
pub fn slot_bytes(config: &Av1Config) -> io::Result<usize> {
    config.validate()?;
    let w = u32::from(config.width);
    let h = u32::from(config.height);
    let bytes_per_sample = if config.bit_depth == 10 { 2 } else { 1 };
    let overflow = || invalid("encoder slot size overflow");
    let y = w.checked_mul(h).ok_or_else(overflow)?;
    let uv = w.div_ceil(2).checked_mul(h.div_ceil(2)).and_then(|samples| samples.checked_mul(2)).ok_or_else(overflow)?;
    let bytes = y.checked_add(uv).and_then(|samples| samples.checked_mul(bytes_per_sample)).ok_or_else(overflow)?;
    Ok(bytes as usize)
}

impl Ring {
    pub fn new(config: &Av1Config, count: u8) -> io::Result<Self> {
        if !(4..=MAX_SLOTS).contains(&count) {
            return Err(invalid("expected 4 to 8 encoder slots"));
        }
        let slot_bytes = slot_bytes(config)?;
        let count = usize::from(count);
        let limit = (u32::MAX as usize).min(isize::MAX as usize);
        if slot_bytes.checked_mul(count).is_none_or(|bytes| bytes > limit) {
            return Err(invalid("encoder ring size overflow"));
        }
        Ok(Self { slots: vec![Slot::Free; count], slot_bytes, last_pts: None })
    }

    pub fn size_bytes(&self) -> usize {
        self.slots.len() * self.slot_bytes
    }

    /// None means backpressure. Retry the same PTS after receiving a Frame echo.
    pub fn acquire(&mut self, pts: i64) -> io::Result<Option<u8>> {
        if self.last_pts.is_some_and(|last| pts <= last) {
            return Err(invalid("input PTS must increase"));
        }
        let Some(index) = self.slots.iter().position(|slot| *slot == Slot::Free) else { return Ok(None) };
        self.slots[index] = Slot::Reserved(pts);
        self.last_pts = Some(pts);
        Ok(Some(index as u8))
    }

    /// A writer can obtain the byte range only while it owns this reservation.
    pub fn writable_range(&self, slot: u8, pts: i64) -> io::Result<std::ops::Range<usize>> {
        let index = usize::from(slot);
        if self.slots.get(index) != Some(&Slot::Reserved(pts)) {
            return Err(invalid("encoder slot is not reserved for this PTS"));
        }
        let start = index * self.slot_bytes;
        Ok(start..start + self.slot_bytes)
    }

    pub fn submit(&mut self, slot: u8, pts: i64) -> io::Result<Message> {
        self.writable_range(slot, pts)?;
        if self.slots.iter().any(|s| matches!(s, Slot::Reserved(earlier) if *earlier < pts)) {
            return Err(invalid("earlier encoder frame still reserved"));
        }
        self.slots[usize::from(slot)] = Slot::Submitted(pts);
        Ok(Message::Frame { slot, pts })
    }

    /// Only the helper's matching Frame echo transfers ownership back. Packets may lag.
    pub fn release(&mut self, slot: u8, pts: i64) -> io::Result<()> {
        let Some(state) = self.slots.get_mut(usize::from(slot)) else { return Err(invalid("unknown encoder slot")) };
        if *state != Slot::Submitted(pts) {
            return Err(invalid("unexpected encoder frame echo"));
        }
        *state = Slot::Free;
        Ok(())
    }

    pub(super) fn has_reservations(&self) -> bool {
        self.slots.iter().any(|s| matches!(s, Slot::Reserved(_)))
    }

    pub(super) fn is_idle(&self) -> bool {
        self.slots.iter().all(|s| *s == Slot::Free)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder_helper::test_config;

    #[test]
    fn odd_planes_round_up_independently_and_ten_bit_uses_words() {
        let config = Av1Config { bit_depth: 8, ..test_config() };
        let bytes = 1279 * 719 + 2 * 640 * 360;
        assert_eq!(slot_bytes(&config).unwrap(), bytes);
        let ten = Av1Config { bit_depth: 10, ..config };
        assert_eq!(slot_bytes(&ten).unwrap(), 2 * bytes);
        assert_eq!(Ring::new(&ten, 8).unwrap().size_bytes(), 8 * 2 * bytes);
    }

    #[test]
    fn refuses_slot_and_mapping_overflow_and_bad_counts() {
        let config = test_config();
        for count in [0, 3, 9, u8::MAX] {
            assert!(Ring::new(&config, count).is_err());
        }
        assert!(slot_bytes(&Av1Config { width: u16::MAX, height: u16::MAX, ..config }).is_err());
        let large = Av1Config { width: 20_000, height: 20_000, bit_depth: 8, ..config };
        assert!(slot_bytes(&large).is_ok());
        assert!(Ring::new(&large, 8).is_err());
    }

    #[test]
    fn full_ring_retries_after_matching_echo_and_rejects_stale_ownership() {
        let mut ring = Ring::new(&test_config(), 4).unwrap();
        let mut end = 0;
        for pts in 0..4 {
            let slot = ring.acquire(pts).unwrap().unwrap();
            let range = ring.writable_range(slot, pts).unwrap();
            assert_eq!(range.start, end);
            end = range.end;
            assert!(ring.release(slot, pts).is_err());
            ring.submit(slot, pts).unwrap();
            assert!(ring.writable_range(slot, pts).is_err());
        }
        assert_eq!(end, ring.size_bytes());
        assert_eq!(ring.acquire(4).unwrap(), None);
        assert!(ring.release(0, 1).is_err());
        assert!(ring.release(4, 0).is_err());
        ring.release(1, 1).unwrap();
        assert!(ring.release(1, 1).is_err());
        assert!(ring.submit(1, 1).is_err());
        assert!(ring.acquire(1).is_err());
        assert_eq!(ring.acquire(4).unwrap(), Some(1));
        assert!(ring.submit(1, 1).is_err());
        ring.submit(1, 4).unwrap();
        assert!(ring.release(1, 1).is_err());
        ring.release(1, 4).unwrap();
    }
}
