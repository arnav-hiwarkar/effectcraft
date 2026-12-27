//! Returning generated pictures in a scaled ladder. One complete set of
//! packed planes per proven source, independent of rate or mux history.

use std::sync::Arc;

use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;
use effectcraft_render::reads::ReadFiles;

use super::{Cx, LadderInput, Phase, Pixels, Scale, Scaled, stopped};
use crate::cert::ExactBatch;
use crate::reuse::Reservation;

const LIMIT: usize = 8;
const LOOKAHEAD: u64 = 56;
const MAX_BYTES: usize = 32 << 20;

struct Saved {
    frame: u64,
    files: Option<ReadFiles>,
    leader: Arc<Pixels>,
    scales: Vec<Arc<Scaled>>,
    bytes: usize,
    _grant: Arc<dyn MemoryHolder>,
}

pub(super) struct Poses {
    budget: usize,
    start: u64,
    owners: Vec<u64>,
    saved: Vec<Saved>,
    pub(super) hits: u64,
}

impl Poses {
    pub(super) fn new(enabled: bool, budget: Option<usize>) -> Self {
        let budget = if enabled { budget.unwrap_or(MAX_BYTES).min(MAX_BYTES) } else { 0 };
        Self { budget, start: 0, owners: vec![], saved: vec![], hits: 0 }
    }

    // Admit the actual outputs first. A speculative hit must never displace
    // another encoder or rely on the permit of a discarded scale.
    pub(super) fn limit(&mut self, room: u64) {
        self.budget = self.budget.min(room as usize);
    }

    pub(super) fn clear(&mut self) {
        self.saved.clear();
        self.owners.clear();
    }

    pub(super) fn yield_to_mux(&mut self) -> bool {
        if self.saved.is_empty() {
            return false;
        }
        self.clear();
        self.budget = 0;
        true
    }

    pub(super) fn representative(&mut self, job: &Cx, first: u64, total: u64) -> Option<u64> {
        if self.budget == 0 || !job.sound() || stopped(job) {
            return None;
        }
        if first < self.start || first - self.start >= self.owners.len() as u64 {
            // Class numbers are local to a proof. Re-evaluate the old witnesses
            // and the next pictures together, then keep absolute frame indices.
            // At most eight witnesses plus 56 destinations fit one ExactBatch.
            let old = self.saved.len();
            let frames: Vec<_> = self.saved.iter().map(|s| s.frame).chain(first..total.min(first.saturating_add(LOOKAHEAD))).collect();
            let Some(batch) = job.timed(Phase::Render, || ExactBatch::for_private_track(job, &frames)) else {
                self.clear();
                self.budget = 0;
                return None;
            };
            self.start = first;
            self.owners.clear();
            self.owners.extend(batch.slots[old..].iter().map(|&slot| batch.draw[slot]));
            self.saved.retain(|s| self.owners.contains(&s.frame));
        }
        self.owners.get((first - self.start) as usize).copied()
    }

    pub(super) fn restore(&mut self, job: &Cx, owner: u64, first: u64, scales: &mut [Scale]) -> Option<Arc<Pixels>> {
        let saved = self.saved.iter().find(|s| s.frame == owner && s.scales.len() == scales.len())?;
        if let Some(kept) = job.kept.get() {
            kept.note(first, saved.files.clone()?);
        }
        // Scale order is immutable. The only layout change is suffix removal,
        // which clears the entire dictionary before releasing its permits.
        for (scale, pixels) in scales.iter_mut().zip(&saved.scales) {
            scale.pixels = Arc::clone(pixels);
        }
        self.hits += 1;
        Some(Arc::clone(&saved.leader))
    }

    pub(super) fn save(&mut self, job: &Cx, owner: u64, first: u64, leader: &Arc<Pixels>, scales: &[Scale]) {
        let next = (first - self.start) as usize + 1;
        if self.saved.len() == LIMIT || !self.owners[next..].contains(&owner) {
            return;
        }
        // Only a known, complete generated draw can stand in for a later
        // logged frame. Preserve the original cache generation on every hit.
        let files = match job.kept.get() {
            Some(kept) if kept.self_contained(first) => kept.files(first),
            Some(_) => return,
            None => None,
        };
        let followers: Vec<_> = scales.iter().map(|s| Arc::clone(&s.pixels)).collect();
        let overhead = size_of::<Saved>() + followers.capacity() * size_of::<Arc<Scaled>>();
        let Some(initial) = storage(leader).and_then(|bytes| bytes.checked_add(overhead)) else { return };
        let Some(bytes) = followers.iter().try_fold(initial, |sum, scale| {
            let payload = match scale.input()? {
                LadderInput::Original(pixels) => storage(pixels)?,
                LadderInput::Widened(words, _) => planes(words)?,
            };
            sum.checked_add(size_of::<Scaled>() + 2 * size_of::<usize>())?.checked_add(payload)
        }) else {
            return;
        };
        let used: usize = self.saved.iter().map(|s| s.bytes).sum();
        let Some(grant) = Reservation::admit(bytes, Some(self.budget.saturating_sub(used))) else { return };
        self.saved.push(Saved { frame: owner, files, leader: Arc::clone(leader), scales: followers, bytes, _grant: grant });
    }
}

fn planes<T>(p: &Planes<T>) -> Option<usize> {
    p.y.capacity().checked_add(p.u.capacity())?.checked_add(p.v.capacity())?.checked_mul(size_of::<T>())
}

fn storage(pixels: &Pixels) -> Option<usize> {
    let Pixels::Yuv420(_, frame) = pixels else { return None };
    let bytes = match frame {
        Frame420::Bits8(p) => planes(p)?,
        Frame420::Bits10(p) => planes(p)?,
    };
    bytes.checked_add(size_of::<Pixels>() + 2 * size_of::<usize>())
}
