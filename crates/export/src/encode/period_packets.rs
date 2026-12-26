//! Compressed samples of fresh, closed groups in mux order. The movie loop
//! owns codec eligibility, scheduling and the destination clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use effectcraft_render::memory::MemoryHolder;

use super::Packet;
use crate::pipeline::period::{self, Hit};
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
    hits: Vec<Hit>,
    keyint: usize,
    remaining: usize,
    packets: Vec<Packet>,
    // Drop the packet storage before releasing either reservation.
    _reservation: Arc<dyn MemoryHolder>,
    _claim: Claim,
}

impl PeriodPackets {
    pub(super) fn new(job: &crate::Cx<'_>, comp: &effectcraft_project::Comp, total: u64, keyint: u32, splice: bool) -> Option<Self> {
        let budget = job.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_SEED_BYTES).min(MAX_SEED_BYTES);
        let claim = Claim::new(bytes)?;
        let reservation = Reservation::admit(bytes, budget)?;
        let mut hits = period::plan(job, comp, total, keyint, splice, bytes)?;
        let frames = hits.last()?.captured;
        let remaining = bytes.checked_sub(hits.capacity().checked_mul(size_of::<Hit>())?)?;
        if frames.checked_mul(size_of::<Packet>())? > remaining {
            return None;
        }
        let mut packets = Vec::new();
        packets.try_reserve_exact(frames).ok()?;
        let remaining = remaining.checked_sub(packets.capacity().checked_mul(size_of::<Packet>())?)?;
        job.plan_replay(u64::try_from(hits.len()).ok()?.checked_mul(u64::from(keyint))?);
        hits.reverse();
        let seed = Seed { hits, keyint: keyint as usize, remaining, packets, _reservation: reservation, _claim: claim };
        Some(Self { seed: Some(seed) })
    }

    pub(super) fn next_hit(&self) -> Option<u64> {
        Some(self.seed.as_ref()?.hits.last()?.at)
    }

    pub(super) fn capture(&mut self, packets: &[Packet]) {
        if let Some(seed) = &mut self.seed
            && seed.append(packets).is_none()
        {
            log::debug!(target: "effectcraft_export", "Abandoned HEVC replay after a packet or storage refusal");
            self.seed = None;
        }
    }

    /// Refuse a missing or excess fresh packet before writing any part of a hit.
    pub(super) fn take_group(&mut self, at: u64) -> Option<&[Packet]> {
        let seed = self.seed.as_mut()?;
        let hit = seed.hits.last()?;
        if hit.at != at || seed.packets.len() != hit.captured || !hit.source.is_multiple_of(seed.keyint) {
            return None;
        }
        let group = seed.packets.get(hit.source..hit.source.checked_add(seed.keyint)?)?;
        seed.hits.pop();
        Some(group)
    }
}

// The pinned software encoder emits one length-prefixed slice, layer and
// temporal id zero, PPS 0. Check the first-slice flag and the slice type too.
fn closed_sample(packet: &Packet, ordinal: usize) -> bool {
    let Some((length, nal)) = packet.data.split_first_chunk::<4>() else { return false };
    let [kind, 1, first, second, ..] = nal else { return false };
    if packet.key != (ordinal == 0) || packet.cto != 0 || u32::from_be_bytes(*length) as usize != nal.len() {
        return false;
    }
    if ordinal == 0 {
        // IDR_N_LP, no_output_of_prior_pics_flag = 0, I slice.
        *kind == 20 << 1 && *first >> 2 == 0b101011
    } else {
        // TRAIL_R, P slice, then eight bits of group-relative picture order.
        let poc = ((*first & 7) << 5) | (*second >> 3);
        *kind == 1 << 1 && *first >> 3 == 0b11010 && usize::from(poc) == ordinal
    }
}

impl Seed {
    fn append(&mut self, packets: &[Packet]) -> Option<()> {
        if packets.len() > self.hits.last()?.captured.checked_sub(self.packets.len())? {
            return None;
        }
        for packet in packets {
            let ordinal = self.packets.len() % self.keyint;
            if packet.data.len() > self.remaining || !closed_sample(packet, ordinal) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_flags_alone_cannot_authorize_reordered_or_non_idr_groups() {
        use craft_video::hevc::{Encoder, EncoderConfig, Frame, RateControl};

        let mut config = EncoderConfig::new(16, 16, 25, 1);
        config.keyint = 3;
        config.rate = RateControl::ConstantQp(24);
        let mut encoder = Encoder::new(config).unwrap();
        let frame = Frame { y: &[64; 256], u: &[128; 64], v: &[128; 64], y_stride: 16, uv_stride: 8 };
        let mut picture = || {
            let p = encoder.encode(&frame).unwrap();
            Packet { data: p.data, key: p.keyframe, cto: 0 }
        };
        let mut idr = picture();
        let mut predicted = picture();
        assert!(closed_sample(&idr, 0) && closed_sample(&predicted, 1));
        assert!(!closed_sample(&predicted, 2));
        predicted.key = true;
        assert!(!closed_sample(&predicted, 0));
        idr.data.pop();
        assert!(!closed_sample(&idr, 0));
    }
}
