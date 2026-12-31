//! Process-wide byte reservations for native export work. Acquire every stage
//! needed for progress together. Do not wait for a refused permit while holding
//! another one. Keep the permit with retained storage until its final consumer
//! retires, including on cancellation. These counters measure estimates, not RSS.
#![cfg(not(target_arch = "wasm32"))]

#[cfg(feature = "pipeline-planner")]
pub mod pipeline;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    Decode,
    Composite,
    Convert,
    Encode,
    Mux,
    Write,
    /// Pictures and compressed output held across render windows.
    Retain,
}

const COUNT: usize = Stage::Retain as usize + 1;

#[derive(Clone, Copy, Debug)]
pub struct StageReceipt {
    pub limit: usize,
    pub live: usize,
    /// Estimated progress storage outside the successful grants.
    pub fallback_bytes: usize,
    pub peak: usize,
    /// Smallest stage and shared headroom observed after a grant using
    /// this stage. None until the first such grant.
    pub low_free: Option<usize>,
    /// Attempts that exceeded this stage's own limit.
    pub denied: usize,
}

impl StageReceipt {
    const EMPTY: Self = Self { limit: usize::MAX, live: 0, fallback_bytes: 0, peak: 0, low_free: None, denied: 0 };
}

/// Cumulative process counters. A smaller window can succeed after several
/// refused attempts. Contention is counted separately from capacity refusals.
#[derive(Clone, Copy, Debug)]
pub struct Receipt {
    pub limit: usize,
    pub live: usize,
    /// Estimated progress storage outside the successful grants.
    pub fallback_bytes: usize,
    pub peak: usize,
    pub grants: usize,
    pub denied: usize,
    pub busy: usize,
    pub fallbacks: usize,
    /// Progress windows currently running without a complete reservation.
    pub unfunded: usize,
    stages: [StageReceipt; COUNT],
}

impl Receipt {
    pub fn stage(&self, stage: Stage) -> StageReceipt {
        self.stages[stage as usize]
    }

    fn grant(&mut self, charges: [usize; COUNT], ceiling: usize) -> bool {
        let limit = self.limit.min(ceiling).saturating_sub(self.fallback_bytes);
        let mut total = charges.iter().try_fold(self.live, |sum, &n| sum.checked_add(n));
        for (stage, n) in self.stages.iter_mut().zip(charges) {
            if n > stage.limit.saturating_sub(stage.fallback_bytes).saturating_sub(stage.live) {
                stage.denied = stage.denied.saturating_add(1);
                total = None;
            }
        }
        let Some(live) = total.filter(|&n| n <= limit) else {
            self.denied = self.denied.saturating_add(1);
            return false;
        };
        self.live = live;
        self.peak = self.peak.max(self.live);
        self.grants = self.grants.saturating_add(1);
        for (stage, n) in self.stages.iter_mut().zip(charges) {
            if n != 0 {
                stage.live += n;
                stage.peak = stage.peak.max(stage.live);
                let free = (limit - self.live).min(stage.limit - stage.fallback_bytes - stage.live);
                stage.low_free = Some(stage.low_free.map_or(free, |low| low.min(free)));
            }
        }
        true
    }
}

#[derive(Debug)]
pub(crate) struct Pool {
    state: Mutex<Receipt>,
    busy: AtomicUsize,
    fallbacks: AtomicUsize,
    unpriced: AtomicUsize,
    #[cfg(target_os = "linux")]
    peak_room: AtomicUsize,
}

impl Pool {
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(Receipt {
                limit,
                live: 0,
                fallback_bytes: 0,
                peak: 0,
                grants: 0,
                denied: 0,
                busy: 0,
                fallbacks: 0,
                unfunded: 0,
                stages: [StageReceipt::EMPTY; COUNT],
            }),
            busy: AtomicUsize::new(0),
            fallbacks: AtomicUsize::new(0),
            unpriced: AtomicUsize::new(0),
            #[cfg(target_os = "linux")]
            peak_room: AtomicUsize::new(usize::MAX),
        }
    }

    // Only bookkeeping under this lock. No callbacks, allocations or work.
    fn state(&self) -> MutexGuard<'_, Receipt> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn receipt(&self) -> Receipt {
        let mut snapshot = *self.state();
        snapshot.busy = self.busy.load(Ordering::Relaxed);
        snapshot.fallbacks = self.fallbacks.load(Ordering::Relaxed);
        snapshot.unfunded += self.unpriced.load(Ordering::Relaxed);
        snapshot
    }

    // Publish the last sampled headroom without taking the accounting lock
    // during /proc reads or acquiring the guard lock from a dispatch callback.
    #[cfg(target_os = "linux")]
    pub(crate) fn set_peak_room(&self, bytes: u64) {
        self.peak_room.store(usize::try_from(bytes).unwrap_or(usize::MAX), Ordering::Release);
    }

    fn try_state(&self) -> Option<MutexGuard<'_, Receipt>> {
        match self.state.try_lock() {
            Ok(state) => Some(state),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {
                self.busy.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    // A single stage (e.g. zero mux allowance) may have refused an otherwise
    // affordable frame. Debit its full estimate, leaving real spare capacity
    // for unrelated work such as an async writer. If we cannot price the
    // exception, decline new grants until it retires.
    pub(crate) fn fallback(&'static self, request: Option<&[(Stage, usize)]>, ceiling: usize) -> Unfunded {
        self.fallbacks.fetch_add(1, Ordering::Relaxed);
        let charges = request.and_then(charges_for).and_then(|charges| {
            let mut state = self.try_state()?;
            let total = charges.iter().try_fold(state.fallback_bytes, |sum, &n| sum.checked_add(n))?;
            if total > ceiling {
                return None;
            }
            state.unfunded += 1;
            state.fallback_bytes = total;
            for (stage, n) in state.stages.iter_mut().zip(charges) {
                stage.fallback_bytes += n;
            }
            Some(charges)
        });
        if charges.is_none() {
            self.unpriced.fetch_add(1, Ordering::AcqRel);
        }
        Unfunded { pool: self, charges }
    }

    pub(crate) fn acquire(&'static self, request: &[(Stage, usize)], ceiling: usize) -> Option<Permit> {
        let charges = charges_for(request);
        let mut state = self.try_state()?;
        let Some(charges) = charges else {
            state.denied = state.denied.saturating_add(1);
            return None;
        };
        // Do not sell a declined frame's capacity to lookahead or workers.
        // Existing owners can always drain without requesting another grant.
        #[cfg(target_os = "linux")]
        let ceiling = ceiling.min(self.peak_room.load(Ordering::Acquire));
        if self.unpriced.load(Ordering::Acquire) != 0 {
            state.denied = state.denied.saturating_add(1);
            return None;
        }
        if !state.grant(charges, ceiling) {
            return None;
        }
        Some(Permit { pool: self, charges })
    }
}

fn charges_for(request: &[(Stage, usize)]) -> Option<[usize; COUNT]> {
    request.iter().try_fold([0usize; COUNT], |mut charges, &(stage, bytes)| {
        let slot = &mut charges[stage as usize];
        *slot = slot.checked_add(bytes)?;
        Some(charges)
    })
}

/// A progress exception retires separately from successful grants.
#[must_use]
pub(crate) struct Unfunded {
    pool: &'static Pool,
    charges: Option<[usize; COUNT]>,
}

impl Drop for Unfunded {
    fn drop(&mut self) {
        if let Some(charges) = self.charges {
            let mut state = self.pool.state();
            state.unfunded -= 1;
            for (i, bytes) in charges.into_iter().enumerate() {
                state.fallback_bytes -= bytes;
                state.stages[i].fallback_bytes -= bytes;
            }
        } else {
            self.pool.unpriced.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// A single owner for an entire reservation. Wrap in an Arc when storage
/// crosses several consumers. Dropping the last owner returns all charges.
#[must_use]
#[derive(Debug)]
pub struct Permit {
    pool: &'static Pool,
    charges: [usize; COUNT],
}

impl Permit {
    pub fn bytes(&self, stage: Stage) -> usize {
        self.charges[stage as usize]
    }

    /// Return capacity after releasing storage. A larger target cannot grow
    /// the grant. A shorter payload alone does not release Vec capacity.
    pub fn shrink_to(&mut self, stage: Stage, bytes: usize) {
        let held = &mut self.charges[stage as usize];
        if bytes < *held {
            let released = *held - bytes;
            let mut state = self.pool.state();
            state.live -= released;
            state.stages[stage as usize].live -= released;
            *held = bytes;
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.pool.state();
        for (i, bytes) in self.charges.into_iter().enumerate() {
            state.live -= bytes;
            state.stages[i].live -= bytes;
        }
    }
}

pub(crate) static SHARED: Pool = Pool::new(crate::CACHE_BUDGET);

/// Guarded exports always meter their windows. Other native callers can
/// opt in to automatic render-window admission. Explicit acquisitions
/// always enforce the shared limits, independently of this flag.
pub fn enabled() -> bool {
    #[cfg(target_os = "linux")]
    if crate::peak::installed() {
        return true;
    }
    std::env::var("EFFECTCRAFT_STAGE_CREDITS").is_ok_and(|value| value == "1")
}

/// Adjust future grants without revoking live buffers. The render memory
/// accountant may impose a lower ceiling at each acquisition.
pub fn set_limit(bytes: usize) {
    SHARED.state().limit = bytes;
}

pub fn set_stage_limit(stage: Stage, bytes: usize) {
    SHARED.state().stages[stage as usize].limit = bytes;
}

pub fn receipt() -> Receipt {
    SHARED.receipt()
}

pub fn try_acquire(stage: Stage, bytes: usize) -> Option<Permit> {
    try_acquire_set(&[(stage, bytes)])
}

/// Reserve all entries together or leave every stage unchanged. Duplicate
/// stages add together. Overflow, pressure and contention all decline.
pub fn try_acquire_set(request: &[(Stage, usize)]) -> Option<Permit> {
    SHARED.acquire(request, effectcraft_render::memory::Accountant::global().budget())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_downstream_stage_never_holds_the_inputs() {
        static POOL: Pool = Pool::new(128);
        POOL.state().stages[Stage::Write as usize].limit = 12;
        let request = [(Stage::Decode, 32), (Stage::Write, 8), (Stage::Write, 5)];
        assert!(POOL.acquire(&request, 128).is_none());
        let refused = POOL.receipt();
        assert_eq!(refused.live, 0);
        assert_eq!(refused.stage(Stage::Decode).peak, 0);
        assert!(refused.stage(Stage::Write).denied > 0);
        let permit = POOL.acquire(&[(Stage::Decode, 128)], 128).unwrap();
        assert_eq!(permit.bytes(Stage::Decode), POOL.receipt().live);
    }

    #[test]
    fn a_mux_exception_only_leaves_the_actual_spare_capacity_for_writes() {
        static POOL: Pool = Pool::new(128);
        POOL.state().stages[Stage::Mux as usize].limit = 0;
        let request = [(Stage::Mux, 32), (Stage::Encode, 64)];
        assert!(POOL.acquire(&request, 128).is_none());
        let progress = POOL.fallback(Some(&request), 128);
        assert!(POOL.acquire(&[(Stage::Write, 33)], 128).is_none());
        let writer = POOL.acquire(&[(Stage::Write, 32)], 128).unwrap();
        assert_eq!(POOL.receipt().live, writer.bytes(Stage::Write));
        assert_eq!(POOL.receipt().stage(Stage::Write).low_free, Some(0));
        drop(progress);
        assert!(POOL.acquire(&[(Stage::Encode, 96)], 128).is_some());
        drop(writer);
        let unknown = POOL.fallback(None, 128);
        assert!(POOL.acquire(&[(Stage::Write, 1)], 128).is_none());
        drop(unknown);
        assert!(POOL.acquire(&[(Stage::Write, 128)], 128).is_some());
    }

    #[test]
    fn pressure_only_changes_future_grants_and_last_owner_returns_the_charge() {
        static POOL: Pool = Pool::new(100);
        let mut permit = POOL.acquire(&[(Stage::Encode, 50), (Stage::Mux, 20)], 100).unwrap();
        POOL.state().limit = 60;
        assert!(POOL.acquire(&[(Stage::Write, 1)], 100).is_none());
        permit.shrink_to(Stage::Mux, 30);
        assert_eq!(permit.bytes(Stage::Mux), 20);
        permit.shrink_to(Stage::Encode, 30);
        let drain = std::sync::Arc::new(permit);
        let writer = std::sync::Arc::clone(&drain);
        drop(drain);
        assert!(POOL.acquire(&[(Stage::Write, 11)], 100).is_none());
        let tail = POOL.acquire(&[(Stage::Write, 10)], 100).unwrap();
        drop(writer);
        let receipt = POOL.receipt();
        assert_eq!(receipt.live, tail.bytes(Stage::Write));
        assert!(receipt.peak > receipt.limit);
        assert_eq!(receipt.stage(Stage::Write).low_free, Some(0));
        drop(tail);
        assert_eq!(POOL.receipt().live, 0);
    }

    #[test]
    fn contention_and_overflow_refuse_without_partial_grants() {
        static POOL: Pool = Pool::new(usize::MAX);
        let lock = POOL.state();
        assert!(POOL.acquire(&[(Stage::Composite, 1)], usize::MAX).is_none());
        drop(lock);
        for stage in [Stage::Convert, Stage::Write] {
            assert!(POOL.acquire(&[(Stage::Convert, usize::MAX), (stage, 1)], usize::MAX).is_none());
        }
        let receipt = POOL.receipt();
        assert!(receipt.busy > 0 && receipt.denied > 0);
        assert_eq!(receipt.peak, 0);
    }
}
