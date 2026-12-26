//! Compressed samples for one complete period. The caller proves that the
//! encoder can restart and that the ordered pictures really do repeat.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use effectcraft_render::memory::MemoryHolder;

use super::Packet;
use crate::reuse::Reservation;

// Bound concurrent seeds even when the process memory accountant is uncapped.
const MAX_SEED_BYTES: usize = 32 << 20;
static ROOM: AtomicUsize = AtomicUsize::new(64 << 20);

struct Claim(usize);

impl Claim {
    fn new(bytes: usize) -> Option<Self> {
        ROOM.try_update(Relaxed, Relaxed, |left| left.checked_sub(bytes)).ok()?;
        Some(Self(bytes))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        ROOM.fetch_add(self.0, Relaxed);
    }
}

pub(super) struct PeriodPackets {
    seed: Option<Seed>,
}

struct Seed {
    frames: usize,
    keyint: usize,
    remaining: usize,
    packets: Vec<Packet>,
    // Drop the packet storage before releasing either reservation.
    _reservation: Arc<dyn MemoryHolder>,
    _claim: Claim,
}

impl PeriodPackets {
    pub(super) fn new(job: &crate::Cx<'_>, frames: u64, keyint: u32) -> Option<Self> {
        if cfg!(target_arch = "wasm32") || !(1..=256).contains(&frames) || keyint == 0 || !frames.is_multiple_of(u64::from(keyint)) {
            return None;
        }
        let frames = frames as usize;
        let budget = job.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_SEED_BYTES).min(MAX_SEED_BYTES);
        if frames.checked_mul(size_of::<Packet>())? > bytes {
            return None;
        }
        let claim = Claim::new(bytes)?;
        let reservation = Reservation::admit(bytes, budget)?;
        let mut packets = Vec::new();
        packets.try_reserve_exact(frames).ok()?;
        let remaining = bytes.checked_sub(packets.capacity().checked_mul(size_of::<Packet>())?)?;
        let seed = Seed { frames, keyint: keyint as usize, remaining, packets, _reservation: reservation, _claim: claim };
        Some(Self { seed: Some(seed) })
    }

    pub(super) fn capture(&mut self, packets: &[Packet]) {
        if let Some(seed) = &mut self.seed
            && seed.append(packets).is_none()
        {
            self.seed = None;
        }
    }

    /// Only consult this after submitting all packets from the seed run.
    pub(super) fn complete(&self) -> Option<&[Packet]> {
        let seed = self.seed.as_ref()?;
        (seed.packets.len() == seed.frames).then_some(seed.packets.as_slice())
    }
}

impl Seed {
    fn append(&mut self, packets: &[Packet]) -> Option<()> {
        if packets.len() > self.frames.checked_sub(self.packets.len())? {
            return None;
        }
        for packet in packets {
            let key = self.packets.len().is_multiple_of(self.keyint);
            if packet.key != key || packet.cto != 0 || packet.data.is_empty() || packet.data.len() > self.remaining {
                return None;
            }
            let mut data = Vec::new();
            data.try_reserve_exact(packet.data.len()).ok()?;
            self.remaining = self.remaining.checked_sub(data.capacity())?;
            data.extend_from_slice(&packet.data);
            self.packets.push(Packet { data, key: packet.key, cto: packet.cto });
        }
        Some(())
    }
}
