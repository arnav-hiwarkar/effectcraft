//! Replay independent groups from the same sealed handle that proved their
//! dependencies. Keep each source snapshot until the job commits, even if
//! another export replaces the cache entry under the same picture address.

use super::{EncodedPacket, EncodedUnit, HistoryReader, Kept, MAX_FILE, MAX_PIECE, Ordering, Piece, Sources, Stream, history, lock};

/// Account for the serialized source lists and cap the number of snapshots
/// separately. EntryFiles also bounds the number and length of paths per list.
const LIST_BUDGET: u64 = 16 << 20;
const MAX_SNAPSHOTS: usize = 1 << 16;

#[derive(Default)]
pub(super) struct Proofs {
    snapshots: Vec<Sources>,
    charged: u64,
}

impl Proofs {
    // Only one movie reader advances at a time. Reserve the worst list before
    // submitting a packet. Settle the actual charge when the cursor is drained.
    fn reserve(&mut self) -> bool {
        self.snapshots.len() < MAX_SNAPSHOTS && self.charged <= LIST_BUDGET - history::MAX_LIST as u64 && self.snapshots.try_reserve(1).is_ok()
    }

    pub(super) fn valid(&self, cache: &super::DiskCache) -> bool {
        self.snapshots.iter().all(|sources| sources.unchanged(cache))
    }
}

pub(super) struct Segment {
    cursor: HistoryReader,
    bytes: u64,
    count: usize,
    per_frame: usize,
}

impl Stream<'_, '_> {
    /// No positive planner result is authority to replay. Effects can observe
    /// LUT stamps in the frame walk itself, including inside nested comps.
    pub(super) fn segment(&self, piece: Piece) -> Option<Box<Segment>> {
        let Piece::Kept { start, end, key } = piece else { return None };
        let frames = end.checked_sub(start)?;
        if self.capture_frames(start)? != frames || !self.cx.sound() || !self.kept.replay_valid_revision() {
            return None;
        }
        let plan = self.keys.get()?;
        if self.cx.choice()?.renderer != plan.on || (plan.actions.is_none() && self.piece_key(start..end, &plan.frames, plan.on)? != key) {
            return None;
        }
        let cache = self.kept.cache;
        let count = usize::try_from(frames).ok()?.checked_mul(self.per_frame)?;
        let bytes = cache.encoded_bytes(key)?;
        if (bytes > MAX_FILE && !self.segment_spill()) || !lock(&self.kept.segments).reserve() {
            return None;
        }
        // Avoid retaining snapshots of in-flight drop lists for every group.
        let generation = cache.drop_generation();
        if cache.is_dropping() {
            return None;
        }
        let cursor = cache.open_history(key, bytes, count, self.cx.job.options.stop)?;
        if cache.drop_generation() != generation || cache.is_dropping() || !self.kept.replay_valid_revision() {
            return None;
        }
        Some(Box::new(Segment { cursor, bytes, count, per_frame: self.per_frame }))
    }
}

impl Segment {
    pub(super) fn large(&self) -> bool {
        self.bytes > MAX_PIECE as u64
    }

    /// Small groups and WebM need an owned unit. Complete all validation
    /// before handing anything to the muxer, so failure is an ordinary miss.
    pub(super) fn buffered(self, kept: &Kept) -> Option<EncodedUnit> {
        let mut packets = Vec::new();
        packets.try_reserve_exact(self.count).ok()?;
        let mut room = MAX_PIECE;
        self.consume(kept, |_, p| {
            room = room.checked_sub(p.data.len()).ok_or_else(|| crate::io("cached segment exceeds memory limit"))?;
            let mut data = Vec::new();
            data.try_reserve_exact(p.data.len()).map_err(crate::io)?;
            data.extend_from_slice(&p.data);
            packets.push(EncodedPacket { data, key: p.key, offset: p.offset, after: p.after });
            Ok(())
        })
        .ok()?;
        Some(EncodedUnit { packets })
    }

    /// Direct MP4 replay has already committed to this group. Propagate any
    /// read, dependency or mux failure to the staged export without retry.
    fn consume(mut self, kept: &Kept, mut write: impl FnMut(u64, &EncodedPacket) -> crate::Result<()>) -> crate::Result<()> {
        let mut payload = 0u64;
        for i in 0..self.count {
            let p = self.cursor.packet().map_err(crate::io)?;
            let picture = i / self.per_frame;
            if p.key != (picture == 0) || p.offset != 0 || p.after as usize != picture + 1 {
                return Err(crate::io("invalid closed group sample order"));
            }
            payload += p.data.len() as u64;
            write(i as u64, p)?;
        }
        let sources = self.cursor.finish(kept.cache).map_err(crate::io)?;
        if !kept.replay_valid_revision() {
            return Err(crate::io("cached segment revision changed during replay"));
        }
        // The sealed length minus payload includes all dependency bytes as
        // well as packet headers. Overcharging can only turn later hits cold.
        let mut proofs = lock(&kept.segments);
        proofs.charged += self.bytes - payload;
        proofs.snapshots.push(sources);
        Ok(())
    }
}

/// The MP4 writer probes frame zero before creating tracks, then asks for
/// that same part again. Only write_packets consumes its open cursor.
pub(super) struct Delivery<'a> {
    pub(super) slot: &'a mut Option<Box<Segment>>,
    pub(super) kept: &'a Kept<'a>,
}

impl Delivery<'_> {
    pub(super) fn write(self, write: impl FnMut(u64, &EncodedPacket) -> crate::Result<()>) -> crate::Result<()> {
        let segment = self.slot.take().ok_or_else(|| crate::io("missing cached segment"))?;
        let frames = segment.count / segment.per_frame;
        segment.consume(self.kept, write)?;
        self.kept.reused.fetch_add(frames as u64, Ordering::Relaxed);
        Ok(())
    }
}
