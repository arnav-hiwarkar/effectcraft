//! Splice only at a real HEVC IDR, while the entire outstanding input
//! queue still shows the same immutable surface. Keep that IDR for the
//! eventual return to the encoder, even if a hold ends halfway through a GOP.
use super::{EncodedPacket, ExportError};

const MAX_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct Hold {
    keyint: usize,
    step: i64,
    // Physical helper indices. A fresh upload invalidates even delayed
    // samples from the old surface, regardless of their key flags.
    sent: u64,
    taken: u64,
    start: Option<u64>,
    group: Vec<Box<[u8]>>,
    bytes: usize,
    parked: Vec<EncodedPacket>,
    cursor: usize,
    ready: Option<EncodedPacket>,
    replayed: u64,
}

fn overflow() -> ExportError {
    ExportError::Encode("held video timestamp overflow".into())
}

// Restrict reuse to one base-layer IDR or TRAIL slice. Allow a leading
// access unit delimiter, but never copy SEI, filler or parameter changes.
// The normal export parser independently checks headers and actual QP.
fn eligible(packet: &EncodedPacket) -> bool {
    let data = match packet.data.as_slice() {
        [0, 0, 0, 3, 70, 1, _, rest @ ..] => rest,
        data => data,
    };
    let Some((len, nal)) = data.split_first_chunk::<4>() else { return false };
    let [kind, 1, first, ..] = nal else { return false };
    if u32::from_be_bytes(*len) as usize != nal.len() {
        return false;
    }
    if packet.key {
        // first_slice_segment_in_pic_flag, no_output_of_prior_pics_flag
        matches!(*kind, 38 | 40) && *first & 0xc0 == 0x80
    } else {
        matches!(*kind, 0 | 2) && *first & 0x80 != 0
    }
}

impl Hold {
    pub(super) fn new(keyint: u32, step: u32) -> Self {
        Self {
            keyint: keyint as usize,
            step: i64::from(step),
            sent: 0,
            taken: 0,
            start: None,
            group: Vec::new(),
            bytes: 0,
            parked: Vec::new(),
            cursor: 0,
            ready: None,
            replayed: 0,
        }
    }

    pub(super) fn replayed(&self) -> u64 {
        self.replayed
    }

    fn reset(&mut self) {
        self.group.clear();
        self.bytes = 0;
        self.cursor = 0;
    }

    pub(super) fn uploaded(&mut self, surface: bool) -> Result<(), ExportError> {
        self.reset();
        self.start = surface.then_some(self.sent);
        self.submitted()
    }

    pub(super) fn submitted(&mut self) -> Result<(), ExportError> {
        self.sent = self.sent.checked_add(1).ok_or_else(overflow)?;
        Ok(())
    }

    fn stamp(&self, extra: u64) -> Result<i64, ExportError> {
        self.taken.checked_add(extra).and_then(|n| i64::try_from(n).ok()).and_then(|n| n.checked_mul(self.step)).ok_or_else(overflow)
    }

    pub(super) fn repeat(&mut self) -> Result<bool, ExportError> {
        if self.parked.is_empty() || self.group.len() != self.keyint {
            return Ok(false);
        }
        if self.ready.is_some() {
            return Err(ExportError::Encode("previous held packet was not consumed".into()));
        }
        let data = self.group.get(self.cursor).ok_or_else(|| ExportError::Encode("missing held video packet".into()))?;
        let pts = self.stamp(self.replayed)?;
        self.ready = Some(EncodedPacket { data: data.to_vec(), pts, dts: pts, key: self.cursor == 0 });
        self.cursor = (self.cursor + 1) % self.group.len();
        self.replayed = self.replayed.checked_add(1).ok_or_else(overflow)?;
        Ok(true)
    }

    pub(super) fn take_ready(&mut self) -> Option<EncodedPacket> {
        self.ready.take()
    }

    // True means the next real batch starts with a clean return point.
    fn capture(&mut self, tail: &[EncodedPacket]) -> bool {
        let Some(packet) = tail.first() else { return false };
        if !eligible(packet) {
            self.reset();
            return false;
        }
        if packet.key {
            if self.group.len() == self.keyint && tail.iter().fold(self.bytes, |bytes, p| bytes.saturating_add(p.data.len())) <= MAX_BYTES {
                return true;
            }
            self.reset();
        } else if self.group.is_empty() {
            return false;
        }
        if self.group.len() >= self.keyint || packet.data.len() > MAX_BYTES - self.bytes {
            self.reset();
        } else {
            self.bytes += packet.data.len();
            self.group.push(packet.data.clone().into_boxed_slice());
        }
        false
    }

    pub(super) fn receive(&mut self, mut batch: Vec<EncodedPacket>, last: bool) -> Result<Vec<EncodedPacket>, ExportError> {
        if !self.parked.is_empty() {
            // A new upload or flush ends replay. Resume on the stored IDR
            // before any pending replies or the newly uploaded picture.
            self.reset();
            self.parked.append(&mut batch);
            batch = std::mem::take(&mut self.parked);
        }
        // Preflight the entire combined reply before an IDR can park its
        // tail. Future submissions must never legitimize an early packet.
        let pending = self.sent.checked_sub(self.taken).ok_or_else(overflow)?;
        if batch.len() as u64 > pending {
            return Err(ExportError::Encode("excess physical packets in held video".into()));
        }
        for (i, packet) in batch.iter().enumerate() {
            if packet.pts != self.stamp(i as u64)? || packet.pts != packet.dts {
                return Err(ExportError::Encode("invalid physical packet order in held video".into()));
            }
        }
        for i in 0..batch.len() {
            if !last && self.start.is_some_and(|start| self.taken >= start) && self.capture(&batch[i..]) {
                self.parked = batch.split_off(i);
                break;
            }
            let stamp = self.stamp(self.replayed)?;
            batch[i].pts = stamp;
            batch[i].dts = stamp;
            self.taken += 1;
        }
        if last && (self.taken != self.sent || self.ready.is_some()) {
            return Err(ExportError::Encode("incomplete held video drain".into()));
        }
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic NAL prefixes with a marker byte for tracking picture order.
    // No codec or device is involved in these queue tests.
    fn packet(index: i64, key: bool, marker: u8) -> EncodedPacket {
        let pts = index * 1001;
        EncodedPacket { data: vec![0, 0, 0, 4, if key { 38 } else { 2 }, 1, 0x80, marker], pts, dts: pts, key }
    }

    fn run(n: u32) -> Hold {
        let mut hold = Hold::new(2, 1001);
        hold.uploaded(true).unwrap();
        for _ in 1..n {
            hold.submitted().unwrap();
        }
        hold
    }

    #[test]
    fn cut_mid_replay_keeps_the_parked_idr_and_all_delayed_pictures_before_the_new_surface() {
        let mut hold = run(6);
        let mut output = hold.receive(vec![packet(0, true, 0), packet(1, false, 1)], false).unwrap();
        assert!(!hold.repeat().unwrap());
        output.extend(hold.receive(vec![packet(2, true, 2), packet(3, false, 3)], false).unwrap());
        for _ in 0..5 {
            assert!(hold.repeat().unwrap());
            output.push(hold.take_ready().unwrap());
        }
        hold.uploaded(true).unwrap();
        output.extend(hold.receive(vec![packet(4, true, 4), packet(5, false, 5)], false).unwrap());
        assert!(!hold.repeat().unwrap());
        output.extend(hold.receive(vec![packet(6, true, 6)], true).unwrap());
        let markers: Vec<_> = output.iter().map(|p| p.data[7]).collect();
        assert_eq!(markers, [0, 1, 0, 1, 0, 1, 0, 2, 3, 4, 5, 6]);
        for (i, packet) in output.iter().enumerate() {
            assert_eq!((packet.pts, packet.dts), (i as i64 * 1001, i as i64 * 1001));
            assert_eq!(packet.key, packet.data[7].is_multiple_of(2));
        }
    }

    #[test]
    fn flush_during_a_hold_returns_the_real_tail_once() {
        let mut hold = run(4);
        let batch = hold.receive(vec![packet(0, true, 0), packet(1, false, 1), packet(2, true, 2)], false).unwrap();
        assert!(hold.repeat().unwrap());
        let replay = hold.take_ready().unwrap();
        let tail = hold.receive(vec![packet(3, false, 3)], true).unwrap();
        assert_eq!(replay.data, batch[0].data);
        assert!(tail[0].key);
        assert_eq!(tail[0].pts, replay.pts + 1001);
        assert_eq!(batch.len() + tail.len() + hold.replayed() as usize, 5);
    }

    #[test]
    fn upload_before_delayed_idr_blocks_replay_even_when_the_old_packets_arrive_together() {
        for surface in [false, true] {
            let mut hold = run(3);
            hold.uploaded(surface).unwrap();
            let batch = hold.receive(vec![packet(0, true, 0), packet(1, false, 1), packet(2, true, 2)], false).unwrap();
            assert_eq!(batch.len(), 3);
            assert!(!hold.repeat().unwrap());
        }
    }

    #[test]
    fn unsafe_return_points_leave_the_stream_unmodified() {
        let mut extra = packet(2, true, 2);
        extra.data.extend_from_slice(&[0, 0, 0, 3, 80, 1, 0x80]);
        let mut cra = packet(2, true, 2);
        cra.data[4] = 42;
        let mut discard = packet(2, true, 2);
        discard.data[6] |= 0x40;
        for idr in [extra, cra, discard] {
            let mut hold = run(3);
            let batch = hold.receive(vec![packet(0, true, 0), packet(1, false, 1), idr], false).unwrap();
            assert_eq!(batch.len(), 3);
            assert!(!hold.repeat().unwrap());
        }
    }

    #[test]
    fn parking_cannot_hide_an_early_or_mistimed_tail_until_a_later_submission() {
        let batch = || vec![packet(0, true, 0), packet(1, false, 1), packet(2, true, 2), packet(3, false, 3)];
        let mut short = run(3);
        assert!(short.receive(batch(), false).is_err());
        assert!(!short.repeat().unwrap());
        let mut bad = batch();
        bad[3].dts -= 1;
        assert!(run(4).receive(bad, false).is_err());
        let mut delayed = run(4);
        delayed.receive(batch(), false).unwrap();
        delayed.uploaded(true).unwrap();
        assert!(delayed.receive(vec![packet(4, true, 4), packet(5, false, 5)], false).is_err());
    }

    #[test]
    fn retiming_cannot_conceal_a_missing_or_mistimed_physical_sample() {
        for bad in [vec![], vec![packet(4, false, 3)]] {
            let mut hold = run(4);
            hold.receive(vec![packet(0, true, 0), packet(1, false, 1), packet(2, true, 2)], false).unwrap();
            assert!(hold.repeat().unwrap());
            hold.take_ready().unwrap();
            assert!(hold.receive(bad, true).is_err());
        }
    }
}
