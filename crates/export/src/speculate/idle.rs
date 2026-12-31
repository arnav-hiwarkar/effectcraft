//! One host-owned handoff per queued output. No lock spans preparation or delivery.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

#[derive(Clone)]
pub struct Revision {
    /// One counter per edit journal, shared with the host.
    pub clock: Arc<AtomicU64>,
    /// Read when the snapshot was taken, never inferred from a later clock.
    pub expected: u64,
}

impl Revision {
    pub(crate) fn current(&self) -> bool {
        self.clock.load(Ordering::Acquire) == self.expected
    }
}

pub(crate) struct Handoff<T> {
    slot: Mutex<(u64, Option<T>)>,
}

impl<T> Default for Handoff<T> {
    fn default() -> Self {
        Self { slot: Mutex::default() }
    }
}

impl<T> Handoff<T> {
    // Foreground arrivals must stick even if the entire export fits between
    // two idle progress callbacks.
    pub(crate) fn take(&self) -> Option<T> {
        let mut state = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = state.0.wrapping_add(1);
        state.1.take()
    }

    pub(crate) fn prepare<E>(
        &self,
        enabled: bool,
        quiet: Duration,
        mut valid: impl FnMut() -> bool,
        run: impl FnOnce(&mut dyn FnMut() -> bool) -> Result<Option<T>, E>,
    ) -> Result<bool, E> {
        if !enabled || quiet < Duration::from_secs(2) || !valid() {
            return Ok(false);
        }
        let epoch = {
            let state = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            if state.1.is_some() {
                return Ok(false);
            }
            state.0
        };
        let Some(ticket) = run(&mut || valid() && self.slot.lock().unwrap_or_else(PoisonError::into_inner).0 == epoch)? else {
            return Ok(false);
        };
        if !valid() {
            return Ok(false);
        }
        let mut state = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 != epoch || state.1.is_some() {
            return Ok(false);
        }
        state.1 = Some(ticket);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_disable_and_single_consumption() {
        let slot = Handoff::<Vec<u8>>::default();
        let quiet = Duration::from_secs(3);
        for (enabled, elapsed) in [(false, quiet), (true, Duration::ZERO)] {
            assert!(!slot.prepare::<()>(enabled, elapsed, || true, |_| panic!()).unwrap());
        }
        let pixels = vec![1, 2, 3, 255];
        assert!(slot.prepare::<()>(true, quiet, || true, |_| Ok(Some(pixels.clone()))).unwrap());
        assert!(!slot.prepare::<()>(true, quiet, || true, |_| panic!()).unwrap());
        assert_eq!(slot.take(), Some(pixels));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn demand_or_edit_during_work_invalidates_even_a_late_completion() {
        for edit in [false, true] {
            let slot = Handoff::default();
            let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
            let published = slot
                .prepare::<()>(
                    true,
                    Duration::from_secs(3),
                    || revision.current(),
                    |granted| {
                        assert!(granted());
                        if edit {
                            revision.clock.fetch_add(1, Ordering::Release);
                        } else {
                            assert_eq!(slot.take(), None);
                        }
                        assert!(!granted());
                        Ok(Some(42))
                    },
                )
                .unwrap();
            assert!(!published);
            assert_eq!(slot.take(), None);
        }
    }
}
