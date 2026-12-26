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
            return Err(bad("unexpected SVT input or plane size"));
        }
        let index = self.sent;
        let mut offset = u64::from(index % SLOTS) * (n + n / 2) as u64;
        for plane in [y, u, v] {
            self.file.write_all_at(plane, offset)?;
            offset += plane.len() as u64;
        }
        self.sent += 1;
        Ok(index)
    }

    // The previous occupant has been imported. No later write has been
    // made to this slot. Advertise a fresh ordinal on the same SVT1 wire.
    pub fn reuse(&mut self, source: u64) -> io::Result<u32> {
        if self.full() || self.sent >= self.frames || self.sent.checked_sub(SLOTS).map(u64::from) != Some(source) {
            return Err(bad("unexpected SVT slot generation or missing credit"));
        }
        let index = self.sent;
        self.sent += 1;
        Ok(index)
    }

    pub fn release(&mut self, index: u32) -> io::Result<()> {
        if index != self.consumed || index >= self.sent {
            return Err(bad("stale or unsolicited SVT slot release"));
        }
        self.consumed += 1;
        Ok(())
    }

    pub fn packet(&mut self, index: u32) -> io::Result<()> {
        if index != self.packets || index >= self.consumed {
            return Err(bad("unexpected SVT output timestamp"));
        }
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
