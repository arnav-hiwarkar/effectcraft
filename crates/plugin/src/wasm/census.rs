//! Per-load upper bound on repeat guest work, and the frame copies made to reach it. Never selects an execution engine.

use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(super) struct Census {
    id: u64,
    abi: u32,
    totals: Mutex<Totals>,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    ok: u64,
    empty: u64,
    setup: u64,
    traps: u64,
    errors: u64,
    readback: u64,
    guest: Duration,
    fuel: u128,
    missing_fuel: u64,
    copies: u64,
}

impl Totals {
    // Even a late failure invalidates the entire load. N − 1 is an optimistic
    // ceiling: concurrent calls can start before the first success is known.
    fn eligible(&self) -> u64 {
        if self.setup + self.traps + self.errors + self.readback + self.missing_fuel == 0 { self.ok.saturating_sub(1) } else { 0 }
    }
}

impl Census {
    pub(super) fn new(abi: u32) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let census = Self { id: NEXT.fetch_add(1, Ordering::Relaxed), abi, totals: Mutex::default() };
        census.emit(&Totals::default());
        census
    }

    #[cfg(test)]
    pub(super) fn eligible_repeats(&self) -> u64 {
        self.totals.lock().unwrap().eligible()
    }

    #[cfg(test)]
    pub(super) fn frame_copies(&self) -> u64 {
        self.totals.lock().unwrap().copies
    }

    fn emit(&self, t: &Totals) {
        let Totals { ok, empty, setup, traps, errors, readback, guest, fuel, missing_fuel, copies } = *t;
        let attempts = ok + empty + setup + traps + errors + readback;
        let _ = writeln!(
            std::io::stderr().lock(),
            "wasm_jit_census load={} abi={} attempts={attempts} ok={ok} empty={empty} setup_failed={setup} traps={traps} errors={errors} \
             readback_failed={readback} guest_ns={} guest_fuel={fuel} missing_fuel={missing_fuel} eligible_repeats={} frame_copies={copies}",
            self.id,
            self.abi,
            guest.as_nanos(),
            t.eligible()
        );
    }

    pub(super) fn attempt(&self, pixels: usize) -> Attempt<'_> {
        Attempt { census: self, pixels, outcome: Outcome::SetupFailed, guest: Duration::ZERO, fuel: None, copies: 0 }
    }
}

enum Outcome {
    SetupFailed,
    Trap,
    ErrorCode,
    ReadbackFailed,
    Success,
}

/// Account for early returns (including allocator and memory errors) without
/// changing their precedence. No counter lock spans a guest call.
pub(super) struct Attempt<'a> {
    census: &'a Census,
    pixels: usize,
    outcome: Outcome,
    guest: Duration,
    fuel: Option<u64>,
    copies: u64,
}

impl Attempt<'_> {
    pub(super) fn returned<E>(&mut self, result: &Result<i32, E>, elapsed: Duration, fuel: Option<u64>) {
        self.guest = elapsed;
        self.fuel = fuel;
        self.outcome = match result {
            Err(_) => Outcome::Trap,
            Ok(0) => Outcome::ReadbackFailed,
            Ok(_) => Outcome::ErrorCode,
        };
    }

    /// Whole frames moved between host and guest memory, staging included and failed calls too.
    /// Zero-filled absent neighbours count; fetching and regridding neighbours does not.
    pub(super) fn copied(&mut self, frames: usize) {
        if self.pixels > 0 {
            self.copies += frames as u64;
        }
    }

    pub(super) fn success(mut self) {
        self.outcome = Outcome::Success;
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let mut t = self.census.totals.lock().unwrap_or_else(|e| e.into_inner());
        t.guest += self.guest;
        t.copies += self.copies;
        if let Some(fuel) = self.fuel {
            t.fuel += u128::from(fuel);
        } else if !matches!(self.outcome, Outcome::SetupFailed) {
            t.missing_fuel += 1;
        }
        match self.outcome {
            Outcome::SetupFailed => t.setup += 1,
            Outcome::Trap => t.traps += 1,
            Outcome::ErrorCode => t.errors += 1,
            Outcome::ReadbackFailed => t.readback += 1,
            Outcome::Success if self.pixels == 0 => t.empty += 1,
            Outcome::Success => t.ok += 1,
        }
        let snapshot = *t;
        drop(t);
        self.census.emit(&snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_calls_count_once_and_incomplete_fuel_revokes_the_load() {
        let c = Census::new(2);
        let mut late = c.attempt(1);
        for _ in 0..3 {
            let mut a = c.attempt(1);
            a.returned(&Ok::<_, ()>(0), Duration::ZERO, Some(1));
            a.success();
        }
        assert_eq!(c.eligible_repeats(), 2);
        late.returned(&Ok::<_, ()>(0), Duration::ZERO, None);
        late.success();
        assert_eq!(c.eligible_repeats(), 0);
    }

    #[test]
    fn failures_and_empty_frames_never_inflate_repeat_work() {
        let c = Census::new(1);
        for pixels in [0, 1] {
            let mut attempt = c.attempt(pixels);
            attempt.returned(&Ok::<_, ()>(0), Duration::ZERO, Some(3));
            attempt.success();
        }
        assert_eq!(c.eligible_repeats(), 0);
        drop(c.attempt(1)); // allocator failed before the render export
        for result in [Err(()), Ok(7), Ok(0)] {
            let mut attempt = c.attempt(1);
            attempt.returned(&result, Duration::ZERO, Some(5));
            // No successful readback, even for the zero return.
        }
        let t = c.totals.lock().unwrap();
        assert_eq!((t.fuel, t.missing_fuel), (2 * 3 + 3 * 5, 0));
        assert_eq!((t.ok, t.empty, t.setup, t.traps, t.errors, t.readback), (1, 1, 1, 1, 1, 1));
    }
}
