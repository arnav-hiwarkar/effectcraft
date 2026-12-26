//! Returning poses in a variable-duration movie. Only the starts of runs
//! already proved by the duration planner need a second comparison.

use std::sync::Arc;

use effectcraft_render::memory::MemoryHolder;

use super::{Cx, Packet};
use crate::cert::ExactBatch;
use crate::reuse::Reservation;

const POSES: usize = 8;
const BATCH: usize = 64;
const MAX_BYTES: usize = 8 << 20;

struct Saved {
    packet: Packet,
    _grant: Arc<dyn MemoryHolder>,
}

pub(super) struct Returns {
    order: Vec<u8>,
    last: [usize; POSES],
    saved: [Option<Saved>; POSES],
    room: usize,
}

impl Returns {
    pub(super) fn plan(job: &Cx<'_>, lengths: &[u32]) -> Option<Self> {
        let room = job.options.cache_budget.unwrap_or(MAX_BYTES).min(MAX_BYTES);
        // At least two different poses are required for a non-adjacent hit.
        if lengths.len() < 20 || room == 0 {
            return None;
        }
        let mut order = Vec::new();
        order.try_reserve_exact(lengths.len()).ok()?;
        let mut last = [0; POSES];
        let mut witnesses = [0; POSES];
        let mut used = 0;
        let mut offset = 0u64;
        for chunk in lengths.chunks(BATCH - POSES) {
            // Recompute the representatives and new destinations together.
            // Slots are local to this classification, even for the witnesses.
            let mut times = [0; BATCH];
            let (prefix, dest) = times[..used + chunk.len()].split_at_mut(used);
            prefix.copy_from_slice(&witnesses[..used]);
            for (time, &length) in dest.iter_mut().zip(chunk) {
                *time = offset;
                offset = offset.checked_add(u64::from(length))?;
            }
            let times = &times[..used + chunk.len()];
            let batch = ExactBatch::for_durations(job, None, times)?;
            if batch.slots.len() != times.len() {
                return None;
            }
            let mut slots = [0; POSES];
            slots[..used].copy_from_slice(&batch.slots[..used]);
            for (&time, &slot) in times[used..].iter().zip(&batch.slots[used..]) {
                let pose = match slots[..used].iter().position(|&s| s == slot) {
                    Some(i) => i,
                    None => {
                        *witnesses.get_mut(used)? = time;
                        slots[used] = slot;
                        used += 1;
                        used - 1
                    }
                };
                last[pose] = order.len();
                order.push(pose as u8);
            }
        }
        if used * 10 > lengths.len() {
            return None;
        }
        Some(Self { order, last, saved: std::array::from_fn(|_| None), room })
    }

    pub(super) fn packet(&self, run: usize) -> Option<&Packet> {
        let pose = usize::from(*self.order.get(run)?);
        Some(&self.saved.get(pose)?.as_ref()?.packet)
    }

    /// Move the fresh packet into the job-local store only after the writer
    /// has checked its IDR and read record. Refusal costs a future encode.
    pub(super) fn finish(&mut self, run: usize, fresh: Option<Packet>) {
        let Some(&pose) = self.order.get(run) else { return };
        let i = usize::from(pose);
        if self.last[i] == run {
            if let Some(saved) = self.saved[i].take() {
                self.room += saved.packet.data.capacity();
            }
            return;
        }
        let Some(packet) = fresh else { return };
        let bytes = packet.data.capacity();
        if let Some(grant) = Reservation::admit(bytes, Some(self.room)) {
            self.room -= bytes;
            self.saved[i] = Some(Saved { packet, _grant: grant });
        }
    }
}
