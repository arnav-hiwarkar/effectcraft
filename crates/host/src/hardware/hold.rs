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
        for i in 0..batch.len() {
            let packet = &batch[i];
            if self.taken >= self.sent || packet.pts != self.stamp(0)? || packet.pts != packet.dts {
                return Err(ExportError::Encode("invalid physical packet order in held video".into()));
            }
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
