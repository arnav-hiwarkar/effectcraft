//! Hold one immutable, verified MP4 group for a run of identical reads.
//! The caller still establishes the action, interval and sealed size for
//! every destination. Mux consumers get independent owned packet buffers.

use std::sync::Arc;

use effectcraft_render::memory::MemoryHolder;

use super::{EncodedPacket, EncodedUnit, GroupMissStage, Ordering, Read, Stream, lock};
use crate::reuse::Reservation;

const LIMIT: usize = 4 << 20;

#[derive(Default)]
pub(super) struct Slot {
    previous: Option<(u128, bool)>,
    held: Option<Box<Held>>,
}

struct Held {
    identity: (u128, bool),
    unit: EncodedUnit,
    proof: usize,
    bytes: u64,
    generation: u64,
    writes: u64,
    _reservation: Arc<dyn MemoryHolder>,
}

// Retention is optional. Refuse allocation failure before exposing any
// part of a new copy, and never move data out of the retained packets.
fn duplicate(unit: &EncodedUnit) -> Option<EncodedUnit> {
    let mut packets = Vec::new();
    packets.try_reserve_exact(unit.packets.len()).ok()?;
    for p in &unit.packets {
        let mut data = Vec::new();
        data.try_reserve_exact(p.data.len()).ok()?;
        data.extend_from_slice(&p.data);
        packets.push(EncodedPacket { key: p.key, offset: p.offset, after: p.after, data });
    }
    Some(EncodedUnit { packets })
}

impl Held {
    fn funded(stream: &Stream, unit: &EncodedUnit) -> Option<Arc<dyn MemoryHolder>> {
        let storage = unit.packets.capacity().checked_mul(size_of::<EncodedPacket>())?.checked_add(size_of::<Self>())?;
        let bytes = unit.packets.iter().try_fold(storage, |sum, p| sum.checked_add(p.data.capacity()))?;
        if bytes > LIMIT || stream.cx.free_memory().is_some_and(|free| bytes as u64 > free / 2) {
            return None;
        }
        Reservation::admit(bytes, stream.cx.options.cache_budget)
    }

    fn replay(&self, stream: &Stream, read: Read, repeated: bool) -> Option<EncodedUnit> {
        let kept = stream.kept;
        let cache = kept.cache;
        if (read.key, repeated) != self.identity || read.bytes != self.bytes || read.packets != self.unit.packets.len() || cache.is_dropping() {
            return None;
        }
        let copy = duplicate(&self.unit)?;
        {
            let proofs = lock(&kept.segments);
            let sources = proofs.snapshots.get(self.proof)?;
            if (repeated && !sources.matches_files(proofs.originals.get(&read.key)?)) || !sources.unchanged(cache) {
                return None;
            }
        }
        // A write can replace the same key at the same size. The counter is
        // only a reason to reread. Authority comes from the original proof.
        if cache.drop_generation() != self.generation || cache.stats().writes != self.writes || cache.is_dropping() || !kept.replay_valid_revision() {
            return None;
        }
        Some(copy)
    }
}

pub(super) fn read(stream: &Stream, read: Read, repeated: bool) -> Result<EncodedUnit, GroupMissStage> {
    let kept = stream.kept;
    let identity = (read.key, repeated);
    let (seen, held) = {
        let mut proofs = lock(&kept.segments);
        (proofs.hold.previous.replace(identity) == Some(identity), proofs.hold.held.take())
    };
    // A single movie reader advances the stream. Drop the previous payload
    // and its reservation before loading or funding a different one.
    if !seen {
        drop(held);
        return stream.buffered_group_with_proof(read, repeated).map(|(unit, _)| unit);
    }
    let stopped = || stream.cx.job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
    if stopped() {
        return Err(GroupMissStage::Read);
    }
    if let Some(held) = held
        && let Some(unit) = held.replay(stream, read, repeated)
    {
        if stopped() {
            return Err(GroupMissStage::Read);
        }
        lock(&kept.segments).hold.held = Some(held);
        return Ok(unit);
    }
    let generation = kept.cache.drop_generation();
    let writes = kept.cache.stats().writes;
    let (unit, proof) = stream.buffered_group_with_proof(read, repeated)?;
    if let Some(reservation) = Held::funded(stream, &unit)
        && let Some(copy) = duplicate(&unit)
    {
        let held = Held { identity, unit, proof, bytes: read.bytes, generation, writes, _reservation: reservation };
        lock(&kept.segments).hold.held = Some(Box::new(held));
        return Ok(copy);
    }
    Ok(unit)
}
