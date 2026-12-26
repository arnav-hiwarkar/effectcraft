//! Track requests, not decoder output. A held picture neither establishes
//! a direction nor interrupts a run of equal steps.
use super::{Format, WINDOW_LIMIT};

// Only short scrub loops earn protection. No payload or source reference
// survives here when a window leaves the pool.
const HISTORY: usize = 16;

struct Visit {
    ordinal: usize,
    distance: Option<usize>,
}

#[derive(Default)]
pub(super) struct Scrub {
    recent: Vec<Visit>,
    step: Option<usize>,
    repeated: bool,
}

impl Scrub {
    pub(super) fn observe(&mut self, target: usize) -> bool {
        let last = self.recent.first().map(|visit| visit.ordinal);
        if last == Some(target) {
            return false;
        }
        let step = last.and_then(|last| last.checked_sub(target));
        self.repeated = step.is_some() && step == self.step;
        self.step = step;

        // Each ordinal occurs once, so the old position counts distinct
        // other pictures requested between visits, including evicted ones.
        let distance = self.recent.iter().position(|visit| visit.ordinal == target);
        if let Some(index) = distance {
            self.recent.remove(index);
        } else if self.recent.len() == HISTORY {
            self.recent.pop();
        }
        self.recent.insert(0, Visit { ordinal: target, distance });
        true
    }

    // Prefer a recently repeated picture. An old short loop loses priority
    // as new ordinals arrive. Ignore unused pictures in overlapping windows.
    pub(super) fn reuse_distance(&self, first: usize, used: u64) -> Option<usize> {
        self.recent
            .iter()
            .enumerate()
            .filter_map(|(age, visit)| {
                let distance = visit.distance?;
                let offset = visit.ordinal.checked_sub(first)?;
                (offset < u64::BITS as usize && used & (1 << offset) != 0).then_some(distance.max(age))
            })
            .min()
    }

    pub(super) fn reverse_stride(&self, format: Format, room: usize, slots: usize) -> bool {
        // Larger skips are seeks. Avoid downloading a whole intervening
        // range for them, or when the next step cannot even fit.
        let available = slots.min(room.min(4 * WINDOW_LIMIT) / format.bytes());
        self.repeated && self.step.is_some_and(|step| (2..=4).contains(&step) && step < available)
    }
}
