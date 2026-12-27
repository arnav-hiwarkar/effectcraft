//! Two process-shared input slots. Only the sidecar maps the file.
//! Acknowledgements identify a generation by frame ordinal, never just a slot.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use super::bad;

const SLOTS: u32 = 2;
pub(super) const WINDOW: u32 = 8;

pub(super) struct Ring {
    pub file: File,
    pixels: usize,
    frames: u32,
    sent: u32,
    consumed: u32,
    packets: u32,
}

impl Ring {
    pub fn new(width: u32, height: u32, frames: u32) -> io::Result<Self> {
        // The validated request bounds this to 4096 × 2160 × 3 bytes.
        let pixels = (width * height) as usize;
        let file = tempfile::tempfile_in("/dev/shm")?;
        file.set_len((pixels * 3) as u64)?;
        Ok(Self { file, pixels, frames, sent: 0, consumed: 0, packets: 0 })
    }

    pub fn full(&self) -> bool {
        self.sent - self.consumed >= SLOTS || self.sent - self.packets >= WINDOW
    }

    pub fn write(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> io::Result<u32> {
        let n = self.pixels;
        if self.full() || self.sent >= self.frames || (y.len(), u.len(), v.len()) != (n, n / 4, n / 4) {
            return Err(bad("unexpected AV1 input or plane size"));
        }
        self.store([(0, y), (0, u), (0, v)])
    }

    fn released_generation(&self, source: u64) -> io::Result<()> {
        if self.full() || self.sent >= self.frames || self.sent.checked_sub(SLOTS).map(u64::from) != Some(source) {
            return Err(bad("unexpected AV1 slot generation or missing credit"));
        }
        Ok(())
    }

    pub fn patch(&mut self, source: u64, changes: [(usize, &[u8]); 3]) -> io::Result<u32> {
        self.released_generation(source)?;
        self.store(changes)
    }

    // Validate every plane before touching any bytes. An I/O failure after
    // a partial write is terminal via Job::send, never a replay opportunity.
    fn store(&mut self, changes: [(usize, &[u8]); 3]) -> io::Result<u32> {
        let n = self.pixels;
        let sizes = [n, n / 4, n / 4];
        for ((start, bytes), len) in changes.into_iter().zip(sizes) {
            if start > len || bytes.len() > len - start {
                return Err(bad("AV1 patch extends outside its plane"));
            }
        }
        let index = self.sent;
        let mut offset = u64::from(index % SLOTS) * (n + n / 2) as u64;
        for ((start, bytes), len) in changes.into_iter().zip(sizes) {
            if !bytes.is_empty() {
                self.file.write_all_at(bytes, offset + start as u64)?;
            }
            offset += len as u64;
        }
        self.sent += 1;
        Ok(index)
    }

    // The previous occupant has been imported. No later write has been
    // made to this slot. Advertise a fresh ordinal on the same wire.
    pub fn reuse(&mut self, source: u64) -> io::Result<u32> {
        self.released_generation(source)?;
        let index = self.sent;
        self.sent += 1;
        Ok(index)
    }

    pub fn release(&mut self, index: u32) -> io::Result<()> {
        if index != self.consumed || index >= self.sent {
            return Err(bad("stale or unsolicited AV1 slot release"));
        }
        self.consumed += 1;
        Ok(())
    }

    pub fn awaiting_release(&self) -> bool {
        self.consumed < self.sent
    }

    pub fn awaiting_end(&self) -> bool {
        self.packets == self.frames
    }

    pub fn check_packet(&self, index: u32) -> io::Result<()> {
        if index != self.packets || index >= self.consumed {
            return Err(bad("unexpected AV1 output timestamp"));
        }
        Ok(())
    }

    pub fn packet(&mut self, index: u32) -> io::Result<()> {
        self.check_packet(index)?;
        self.packets += 1;
        Ok(())
    }

    pub fn submitted_all(&self) -> bool {
        self.sent == self.frames
    }

    pub fn drained(&self, count: u32) -> bool {
        self.packets == self.frames && count == self.frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_wait_for_import_and_packet_credits_and_never_touch_the_other_slot() -> io::Result<()> {
        let mut ring = Ring::new(64, 64, WINDOW + 1)?;
        for value in [20, 80] {
            ring.write(&[value; 4096], &[value; 1024], &[value; 1024])?;
        }
        let edits: [(usize, &[u8]); 3] = [(4095, &[1]), (0, &[]), (1023, &[2])];
        assert!(ring.patch(0, edits).is_err());
        ring.release(0)?;
        assert!(ring.patch(1, edits).is_err());
        assert!(ring.patch(0, [(1, &[3]), (0, &[]), (usize::MAX, &[2])]).is_err());
        assert_eq!(ring.patch(0, edits)?, 2);
        let mut bytes = vec![0; 6144 * 2];
        ring.file.read_exact_at(&mut bytes, 0)?;
        let mut expected = vec![20; 6144];
        expected[4095] = 1;
        expected[6143] = 2;
        assert_eq!(&bytes[..6144], expected.as_slice());
        assert!(bytes[6144..].iter().all(|&byte| byte == 80));
        for i in 1..WINDOW {
            ring.release(i)?;
            if ring.sent < WINDOW {
                ring.reuse(u64::from(i))?;
            }
        }
        let source = u64::from(WINDOW - SLOTS);
        assert!(ring.patch(source, edits).is_err());
        ring.packet(0)?;
        assert!(ring.patch(0, edits).is_err());
        assert_eq!(ring.patch(source, edits)?, WINDOW);
        assert!(!ring.drained(WINDOW + 1));
        ring.release(WINDOW)?;
        for i in 1..=WINDOW {
            ring.packet(i)?;
        }
        assert!(ring.drained(WINDOW + 1));
        Ok(())
    }

    #[test]
    fn retained_input_advances_ordinals_without_overwriting_or_bypassing_credits() -> io::Result<()> {
        let mut ring = Ring::new(64, 64, WINDOW + 1)?;
        assert!(ring.reuse(0).is_err());
        for color in [32, 190] {
            ring.write(&[color; 4096], &[color + 1; 1024], &[color + 2; 1024])?;
        }
        let mut before = vec![0; 4096 * 3];
        ring.file.read_exact_at(&mut before, 0)?;
        assert!(ring.reuse(0).is_err());
        for i in 0..WINDOW - SLOTS {
            ring.release(i)?;
            assert!(ring.reuse(u64::from(i) + 1).is_err());
            assert_eq!(ring.reuse(u64::from(i))?, i + SLOTS);
        }
        for i in WINDOW - SLOTS..WINDOW {
            ring.release(i)?;
        }
        assert!(ring.reuse(u64::from(WINDOW - SLOTS)).is_err());
        ring.packet(0)?;
        assert!(ring.reuse(0).is_err());
        assert_eq!(ring.reuse(u64::from(WINDOW - SLOTS))?, WINDOW);
        ring.release(WINDOW)?;
        for i in 1..=WINDOW {
            ring.packet(i)?;
        }
        assert!(ring.drained(WINDOW + 1));
        assert!(ring.reuse(u64::from(WINDOW + 1 - SLOTS)).is_err());
        let mut after = vec![0; before.len()];
        ring.file.read_exact_at(&mut after, 0)?;
        assert_eq!(before, after);
        Ok(())
    }

    #[test]
    fn late_packets_and_stale_releases_cannot_grant_another_slot() -> io::Result<()> {
        let mut ring = Ring::new(64, 64, WINDOW + 1)?;
        let submit = |r: &mut Ring| r.write(&[r.sent as u8; 4096], &[13; 1024], &[42; 1024]);
        assert!(ring.release(0).is_err());
        submit(&mut ring)?;
        submit(&mut ring)?;
        assert!(ring.packet(0).is_err());
        assert!(ring.release(1).is_err());
        assert!(submit(&mut ring).is_err());
        ring.release(0)?;
        submit(&mut ring)?;
        assert!(ring.release(0).is_err());
        assert!(submit(&mut ring).is_err());
        let mut slots = vec![0; 4096 * 3];
        ring.file.read_exact_at(&mut slots, 0)?;
        for (slot, expected) in slots.as_chunks::<6144>().0.iter().zip([2, 1]) {
            assert!(slot[..4096].iter().all(|&x| x == expected));
            assert!(slot[4096..5120].iter().all(|&x| x == 13));
            assert!(slot[5120..].iter().all(|&x| x == 42));
        }
        for i in 1..WINDOW {
            ring.release(i)?;
            if ring.sent < WINDOW {
                submit(&mut ring)?;
            }
        }
        assert!(submit(&mut ring).is_err());
        assert!(!ring.drained(WINDOW + 1));
        ring.packet(0)?;
        submit(&mut ring)?;
        ring.release(WINDOW)?;
        assert!(ring.packet(0).is_err());
        for i in 1..=WINDOW {
            ring.packet(i)?;
        }
        assert!(ring.drained(WINDOW + 1));
        assert!(!ring.drained(WINDOW));
        Ok(())
    }
}
