//! Reuse verified MP4 groups for a hold or an alternating pair. The caller
//! establishes the action, interval and sealed size for every destination.
//! Mux consumers get independent owned packet buffers.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use effectcraft_render::memory::MemoryHolder;

use super::{EncodedPacket, EncodedUnit, GroupMissStage, MAX_PIECE, Ordering, Read, Stream, lock};
use crate::reuse::Reservation;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    stream: u128,
    key: u128,
    bytes: u64,
    packets: usize,
    repeated: bool,
}

struct Candidate {
    identity: Identity,
    held: Option<Held>,
}

// None lends the entire allowance to one reader. Overlapping readers can
// still use the ordinary verified read without borrowing a second allowance.
pub(super) struct Slot(Option<Vec<Candidate>>);

impl Default for Slot {
    fn default() -> Self {
        Self(Some(Vec::new()))
    }
}

struct Held {
    unit: EncodedUnit,
    proof: usize,
    generation: u64,
    writes: u64,
    reservation: Arc<dyn MemoryHolder>,
}

fn stopped(stop: Option<&AtomicBool>) -> bool {
    stop.is_some_and(|stop| stop.load(Ordering::Relaxed))
}

// Match the disk reader's cancellation granularity for large packets.
// Never move a payload out of the immutable copy.
fn duplicate(unit: &EncodedUnit, stop: Option<&AtomicBool>) -> Option<EncodedUnit> {
    let mut packets = Vec::new();
    packets.try_reserve_exact(unit.packets.len()).ok()?;
    for p in &unit.packets {
        let mut data = Vec::new();
        data.try_reserve_exact(p.data.len()).ok()?;
        if stop.is_some() {
            for chunk in p.data.chunks(64 << 10) {
                if stopped(stop) {
                    return None;
                }
                data.extend_from_slice(chunk);
            }
        } else {
            data.extend_from_slice(&p.data);
        }
        packets.push(EncodedPacket { key: p.key, offset: p.offset, after: p.after, data });
    }
    Some(EncodedUnit { packets })
}

impl Held {
    fn funded(stream: &Stream, unit: &EncodedUnit, retained: usize) -> Option<Arc<dyn MemoryHolder>> {
        let storage = unit.packets.capacity().checked_mul(size_of::<EncodedPacket>())?.checked_add(size_of::<Candidate>())?;
        let bytes = unit.packets.iter().try_fold(storage, |sum, p| sum.checked_add(p.data.capacity()))?;
        let budget = stream.cx.options.cache_budget.unwrap_or(MAX_PIECE).min(MAX_PIECE);
        let remaining = budget.checked_sub(retained)?;
        if bytes > remaining || stream.cx.free_memory().is_some_and(|free| (bytes + retained) as u64 > free / 2) {
            return None;
        }
        Reservation::admit(bytes, Some(remaining))
    }

    fn replay(&self, stream: &Stream, identity: Identity) -> Option<EncodedUnit> {
        let kept = stream.kept;
        let cache = kept.cache;
        let current = || cache.drop_generation() == self.generation && cache.stats().writes == self.writes && !cache.is_dropping();
        // A write may replace the same address at the same size. Check
        // before allocating and again after the copy and source checks.
        if !current() {
            return None;
        }
        let copy = duplicate(&self.unit, stream.cx.job.options.stop)?;
        {
            let proofs = lock(&kept.segments);
            let sources = proofs.snapshots.get(self.proof)?;
            if (identity.repeated && !sources.matches_files(proofs.originals.get(&identity.key)?)) || !sources.unchanged(cache) {
                return None;
            }
        }
        (current() && kept.replay_valid_revision()).then_some(copy)
    }
}

fn load(recent: &mut Vec<Candidate>, stream: &Stream, read: Read, repeated: bool) -> Result<EncodedUnit, GroupMissStage> {
    let identity = Identity { stream: stream.key, key: read.key, bytes: read.bytes, packets: read.packets, repeated };
    recent.retain(|c| c.identity.stream == identity.stream && (c.identity.key != identity.key || c.identity == identity));
    let disk = || stream.buffered_group_with_proof(read, repeated);
    let Some(index) = recent.iter().position(|c| c.identity == identity) else {
        // A first occurrence costs only a hint. Forget the oldest address
        // before reading any payload for a third group.
        if recent.len() == 2 {
            recent.remove(0);
        }
        let (unit, _) = disk()?;
        if recent.try_reserve_exact(1).is_ok() {
            recent.push(Candidate { identity, held: None });
        }
        return Ok(unit);
    };
    let stop = stream.cx.job.options.stop;
    if let Some(held) = recent.remove(index).held
        && let Some(unit) = held.replay(stream, identity)
    {
        recent.push(Candidate { identity, held: Some(held) });
        return Ok(unit);
    }
    if stopped(stop) {
        return Err(GroupMissStage::Read);
    }
    let cache = stream.kept.cache;
    let generation = cache.drop_generation();
    let writes = cache.stats().writes;
    let (unit, proof) = disk()?;
    // At most one other entry survives removal. Charge its actual retained
    // capacity before reserving another payload, including on alternating reads.
    let retained = recent.first().and_then(|c| c.held.as_ref()).map_or(0, |held| held.reservation.bytes());
    if let Some(reservation) = Held::funded(stream, &unit, retained)
        && let Some(copy) = duplicate(&unit, stop)
    {
        let held = Held { unit, proof, generation, writes, reservation };
        recent.push(Candidate { identity, held: Some(held) });
        return Ok(copy);
    }
    recent.push(Candidate { identity, held: None });
    Ok(unit)
}

pub(super) fn read(stream: &Stream, read: Read, repeated: bool) -> Result<EncodedUnit, GroupMissStage> {
    let stop = stream.cx.job.options.stop;
    if stopped(stop) {
        return Err(GroupMissStage::Read);
    }
    let slot = lock(&stream.kept.segments).hold.0.take();
    let Some(mut recent) = slot else {
        return stream.buffered_group_with_proof(read, repeated).map(|(unit, _)| unit);
    };
    let result = load(&mut recent, stream, read, repeated);
    let result = if stopped(stop) { Err(GroupMissStage::Read) } else { result };
    if result.is_err() {
        recent.clear();
    }
    lock(&stream.kept.segments).hold.0 = Some(recent);
    result
}
