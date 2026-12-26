//! Track requests, not decoder output. A held picture neither establishes
//! a direction nor interrupts a run of equal steps.
use super::{Format, WINDOW_LIMIT};

#[derive(Default)]
pub(super) struct Scrub {
    last: Option<usize>,
    step: Option<usize>,
    repeated: bool,
}

impl Scrub {
    pub(super) fn observe(&mut self, target: usize) {
        if self.last == Some(target) {
            return;
        }
        let step = self.last.and_then(|last| last.checked_sub(target));
        self.repeated = step.is_some() && step == self.step;
        self.step = step;
        self.last = Some(target);
    }

    pub(super) fn reverse_stride(&self, format: Format, room: usize, slots: usize) -> bool {
        // Larger skips are seeks. Avoid downloading a whole intervening
        // range for them, or when the next step cannot even fit.
        let available = slots.min(room.min(4 * WINDOW_LIMIT) / format.bytes());
        self.repeated && self.step.is_some_and(|step| (2..=4).contains(&step) && step < available)
    }
}
