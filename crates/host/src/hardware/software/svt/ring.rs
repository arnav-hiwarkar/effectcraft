//! Two process-shared input slots. Only the sidecar maps the file.
//! Acknowledgements identify a generation by frame ordinal, never just a slot.

use std::fs::File;
use std::io::{self, IoSlice, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;

use super::bad;

const SLOTS: u32 = 2;
pub(super) const WINDOW: u32 = 8;

// The three planes occupy one contiguous slot. Keep the caller's slices
// borrowed through every short write, including a stop inside U or V.
fn write_planes(file: &mut impl Write, planes: [&[u8]; 3]) -> io::Result<()> {
    let mut slices = planes.map(IoSlice::new);
    let mut pending = &mut slices[..];
    while !pending.is_empty() {
        match file.write_vectored(pending) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut pending, n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

// A moving grey title can change every luma row but keep both chroma
// planes constant. Check both together so a nonuniform plane stops the
// scan even when its partner is uniform. Input lengths are validated.
fn flat_chroma(u: &[u8], v: &[u8]) -> Option<[u8; 2]> {
    let (&cb, &cr) = (u.first()?, v.first()?);
    let (us, ut) = u.as_chunks::<64>();
    let (vs, vt) = v.as_chunks::<64>();
    let same = us.iter().zip(vs).all(|(a, b)| a == &[cb; 64] && b == &[cr; 64])
        && ut.iter().zip(vt).all(|(&a, &b)| a == cb && b == cr);
    same.then_some([cb, cr])
}

pub(super) struct Ring {
    pub file: File,
    pixels: usize,
    frames: u32,
    sent: u32,
    consumed: u32,
    packets: u32,
    frozen: bool,
    // Proof about the physical slots, independent of packet delivery.
    chroma: [Option<[u8; 2]>; SLOTS as usize],
}

impl Ring {
    pub fn new(width: u32, height: u32, frames: u32) -> io::Result<Self> {
        // The validated request bounds this to 4096 × 2160 × 3 bytes.
        let pixels = (width * height) as usize;
        let file = tempfile::tempfile_in("/dev/shm")?;
        file.set_len((pixels * 3) as u64)?;
        Ok(Self { file, pixels, frames, sent: 0, consumed: 0, packets: 0, frozen: false, chroma: [None; SLOTS as usize] })
    }

    // Only a verified static SVT pair can give up write access permanently.
    // Multiple reads of the same bytes can then be queued before the first
    // import completes. Each still requires its own ordered release and packet.
    pub fn freeze_pair(&mut self) -> io::Result<()> {
        if self.sent != SLOTS || self.frozen {
            return Err(bad("expected two initial AV1 slot uploads"));
        }
        self.frozen = true;
        Ok(())
    }

    pub fn full(&self) -> bool {
        (!self.frozen && self.sent - self.consumed >= SLOTS) || self.sent - self.packets >= WINDOW
    }

    pub fn write(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> io::Result<u32> {
        let n = self.pixels;
        if self.full() || self.sent >= self.frames || (y.len(), u.len(), v.len()) != (n, n / 4, n / 4) {
            return Err(bad("unexpected AV1 input or plane size"));
        }
        self.store([(0, y), (0, u), (0, v)])
    }

    fn check_generation(&self, source: u64) -> io::Result<()> {
        if self.full() || self.sent >= self.frames || self.sent.checked_sub(SLOTS).map(u64::from) != Some(source) {
            return Err(bad("unexpected AV1 slot generation or missing credit"));
        }
        Ok(())
    }

    pub fn patch(&mut self, source: u64, changes: [(usize, &[u8]); 3]) -> io::Result<u32> {
        self.check_generation(source)?;
        self.store(changes)
    }

    // Validate every plane before touching any bytes. An I/O failure after
    // a partial write is terminal via Job::send, never a replay opportunity.
    fn store(&mut self, changes: [(usize, &[u8]); 3]) -> io::Result<u32> {
        if self.frozen {
            return Err(bad("cannot overwrite a frozen AV1 slot"));
        }
        let n = self.pixels;
        let sizes = [n, n / 4, n / 4];
        for ((start, bytes), len) in changes.into_iter().zip(sizes) {
            if start > len || bytes.len() > len - start {
                return Err(bad("AV1 patch extends outside its plane"));
            }
        }
        let index = self.sent;
        let mut offset = u64::from(index % SLOTS) * (n + n / 2) as u64;
        let slot = (index % SLOTS) as usize;
        if changes.map(|(_, bytes)| bytes.len()) == sizes {
            // Bounds validation above implies three zero starts. Drop the
            // previous proof before any write that could fail part way.
            let [y, u, v] = changes.map(|(_, bytes)| bytes);
            let previous = self.chroma[slot].take();
            let flat = if previous.is_some() || self.frames - index > SLOTS { flat_chroma(u, v) } else { None };
            if flat.is_some() && flat == previous {
                self.file.write_all_at(y, offset)?;
            } else {
                // The host is the only cursor user (the helper reopens the
                // descriptor). Reposition even after a retained ordinal.
                self.file.seek(SeekFrom::Start(offset))?;
                write_planes(&mut self.file, [y, u, v])?;
            }
            self.chroma[slot] = flat;
        } else {
            if !changes[1].1.is_empty() || !changes[2].1.is_empty() {
                self.chroma[slot] = None;
            }
            for ((start, bytes), len) in changes.into_iter().zip(sizes) {
                if !bytes.is_empty() {
                    self.file.write_all_at(bytes, offset + start as u64)?;
                }
                offset += len as u64;
            }
        }
        self.sent += 1;
        Ok(index)
    }

    // The previous occupant is released or permanently immutable. In
    // either case the helper still imports a fresh ordinal on the same wire.
    pub fn reuse(&mut self, source: u64) -> io::Result<u32> {
        self.check_generation(source)?;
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
    fn frozen_slots_allow_only_reads_and_keep_the_packet_window_and_release_order() -> io::Result<()> {
        let mut ring = Ring::new(64, 64, WINDOW + 1)?;
        let upload = |ring: &mut Ring| ring.write(&[90; 4096], &[128; 1024], &[128; 1024]);
        upload(&mut ring)?;
        assert!(ring.freeze_pair().is_err());
        upload(&mut ring)?;
        assert!(ring.full());
        ring.freeze_pair()?;
        assert!(upload(&mut ring).is_err());
        assert!(ring.patch(0, [(0, &[10]), (0, &[]), (0, &[])]).is_err());
        for i in SLOTS..WINDOW {
            assert!(ring.reuse(u64::from(i - 1)).is_err());
            assert_eq!(ring.reuse(u64::from(i - SLOTS))?, i);
        }
        assert!(ring.full());
        assert!(ring.release(1).is_err());
        assert!(ring.packet(0).is_err());
        ring.release(0)?;
        assert!(ring.full());
        ring.packet(0)?;
        assert!(!ring.full());
        assert!(upload(&mut ring).is_err());
        ring.reuse(u64::from(WINDOW - SLOTS))?;
        for i in 1..=WINDOW {
            assert!(ring.packet(i).is_err());
            ring.release(i)?;
            assert!(!ring.drained(WINDOW + 1));
            ring.packet(i)?;
        }
        assert!(ring.drained(WINDOW + 1));
        Ok(())
    }

    #[test]
    fn dense_upload_resumes_inside_each_plane_after_short_writes() -> io::Result<()> {
        struct Sink {
            bytes: Vec<u8>,
            steps: std::vec::IntoIter<io::Result<usize>>,
        }
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.write_vectored(&[IoSlice::new(bytes)])
            }

            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                let limit = self.steps.next().unwrap_or(Ok(usize::MAX))?;
                let before = self.bytes.len();
                self.bytes.extend(bufs.iter().flat_map(|s| s.iter().copied()).take(limit));
                Ok(self.bytes.len() - before)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let planes: [&[u8]; 3] = [b"abcdefgh", b"ij", b"kl"];
        let steps = vec![Ok(3), Err(io::ErrorKind::Interrupted.into()), Ok(6), Ok(2)];
        let mut sink = Sink { bytes: Vec::new(), steps: steps.into_iter() };
        write_planes(&mut sink, planes)?;
        assert_eq!(sink.bytes, b"abcdefghijkl");
        sink.bytes.clear();
        sink.steps = vec![Ok(8), Ok(0)].into_iter();
        assert_eq!(write_planes(&mut sink, planes).unwrap_err().kind(), io::ErrorKind::WriteZero);
        assert_eq!(sink.bytes, planes[0]);
        Ok(())
    }

    #[test]
    fn dense_writes_after_retention_and_sparse_edits_seek_to_the_released_slot() -> io::Result<()> {
        let mut ring = Ring::new(64, 64, 5)?;
        for value in [11, 22] {
            ring.write(&[value; 4096], &[value; 1024], &[value; 1024])?;
        }
        ring.release(0)?;
        ring.reuse(0)?;
        ring.release(1)?;
        ring.patch(1, [(4095, &[7]), (0, &[]), (0, &[3])])?;
        ring.release(2)?;
        ring.write(&[31; 4096], &[32; 1024], &[33; 1024])?;
        let mut slots = vec![0; 2 * 6144];
        ring.file.read_exact_at(&mut slots, 0)?;
        let mut expected = vec![22; 6144];
        expected[4095] = 7;
        expected[5120] = 3;
        assert_eq!(&slots[6144..], expected);
        assert!(slots[..4096].iter().all(|&byte| byte == 31));
        assert!(slots[4096..5120].iter().all(|&byte| byte == 32));
        assert!(slots[5120..6144].iter().all(|&byte| byte == 33));
        assert_eq!(ring.file.metadata()?.len(), slots.len() as u64);
        Ok(())
    }

    #[test]
    fn flat_chroma_survives_luma_changes_but_never_hides_a_chroma_edit() -> io::Result<()> {
        // Deliberately leave a tail after the last whole comparison block.
        let mut ring = Ring::new(66, 66, 8)?;
        let n = 66 * 66;
        let slot = n + n / 2;
        let mut expected = vec![0; 2 * slot];
        let mut actual = expected.clone();
        for i in 0u32..8 {
            if i >= 2 {
                ring.release(i - 2)?;
            }
            let base = (i % 2) as usize * slot;
            let chroma = base + n;
            if i == 3 {
                ring.patch(1, [(0, &[]), (13, &[17]), (0, &[])])?;
                expected[chroma + 13] = 17;
            } else {
                let y = vec![40 + i as u8; n];
                let u = vec![if i % 2 == 0 { 128 } else { 96 }; n / 4];
                let mut v = vec![145; n / 4];
                if i == 4 {
                    v[n / 4 - 1] = 23;
                } else if i == 7 {
                    v[65] = 24;
                }
                ring.write(&y, &u, &v)?;
                expected[base..chroma].copy_from_slice(&y);
                expected[chroma..chroma + n / 4].copy_from_slice(&u);
                expected[chroma + n / 4..base + slot].copy_from_slice(&v);
            }
            ring.file.read_exact_at(&mut actual, 0)?;
            assert_eq!(actual, expected, "slot contents after picture {i}");
        }
        Ok(())
    }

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
