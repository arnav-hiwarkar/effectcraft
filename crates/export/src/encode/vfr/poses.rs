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
    order: Vec<Option<u8>>,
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
        let mut candidates = Candidates::default();
        candidates.assign(job, lengths, &mut order, true)?;
        if candidates.evictions != 0 {
            // A slot can have represented different pictures before eviction.
            // No provisional assignment may survive into the writer.
            order.clear();
            candidates.assign(job, lengths, &mut order, false)?;
        }
        let mut last = [0; POSES];
        let mut seen = [false; POSES];
        let mut fresh = 0;
        for (run, &pose) in order.iter().enumerate() {
            if let Some(i) = pose.map(usize::from) {
                fresh += usize::from(!seen[i]);
                seen[i] = true;
                last[i] = run;
            } else {
                fresh += 1;
            }
        }
        if fresh * 10 > lengths.len() {
            return None;
        }
        Some(Self { order, last, saved: std::array::from_fn(|_| None), room })
    }

    pub(super) fn packet(&self, run: usize) -> Option<&Packet> {
        let pose = usize::from(self.order.get(run).copied().flatten()?);
        Some(&self.saved.get(pose)?.as_ref()?.packet)
    }

    /// Move the fresh packet into the job-local store only after the writer
    /// has checked its IDR and read record. Refusal costs a future encode.
    pub(super) fn finish(&mut self, run: usize, fresh: Option<Packet>) {
        let Some(&Some(pose)) = self.order.get(run) else { return };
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

/// A short intro can exhaust a first-seen dictionary before the loop starts.
/// Misra-Gries counters select witnesses only. Equality always comes from a
/// joint classification with those witnesses, including on the second pass.
#[derive(Default)]
struct Candidates {
    witnesses: [u64; POSES],
    counts: [usize; POSES],
    used: usize,
    evictions: usize,
}

impl Candidates {
    fn assign(&mut self, job: &Cx<'_>, lengths: &[u32], order: &mut Vec<Option<u8>>, learn: bool) -> Option<()> {
        let mut offset = 0u64;
        for chunk in lengths.chunks(BATCH - POSES) {
            let mut times = [0; BATCH];
            let prefix = self.used;
            let times = &mut times[..prefix + chunk.len()];
            times[..prefix].copy_from_slice(&self.witnesses[..prefix]);
            for (time, &length) in times[prefix..].iter_mut().zip(chunk) {
                *time = offset;
                offset = offset.checked_add(u64::from(length))?;
            }
            let batch = ExactBatch::for_durations(job, None, times)?;
            if batch.slots.len() != times.len() {
                return None;
            }
            let mut slots = [0; POSES];
            slots[..prefix].copy_from_slice(&batch.slots[..prefix]);
            for (&time, &slot) in times[prefix..].iter().zip(&batch.slots[prefix..]) {
                let mut pose = (0..self.used).find(|&i| self.counts[i] != 0 && slots[i] == slot);
                if learn {
                    if let Some(i) = pose {
                        self.counts[i] += 1;
                    } else if let Some(i) = self.counts.iter().position(|&n| n == 0) {
                        self.witnesses[i] = time;
                        self.counts[i] = 1;
                        self.used = self.used.max(i + 1);
                        slots[i] = slot;
                        pose = Some(i);
                    } else {
                        // Each cancellation removes nine distinct occurrences.
                        // At least one in each such set must miss an eight-pose cache.
                        self.evictions += 1;
                        if self.evictions * 10 > lengths.len() {
                            return None;
                        }
                        for count in &mut self.counts {
                            *count -= 1;
                        }
                    }
                }
                order.push(pose.map(|i| i as u8));
            }
        }
        Some(())
    }
}
