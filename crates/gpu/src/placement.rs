//! Optional diagnostics for the GPU compositing walk. Keep the observation local
//! to one stack until finish: context-wide transfer deltas mix concurrent frames.

pub mod smart;

use std::ffi::OsStr;
use std::sync::{Mutex, PoisonError};

/// Cumulative placement on one GPU context. Stack outcomes are disjoint and
/// describe GpuFx attempts, including speculative work, not delivered frames.
/// CPU-origin chains, source uploads and the final sink are outside this scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlacementStats {
    /// Finished with accepted GPU steps and no synchronous texture read on this encoder.
    pub resident_stacks: u64,
    /// No accepted effect steps and no readback, e.g. all groups disabled.
    pub empty_stacks: u64,
    /// Returned a texture after a synchronous read, including kernel analysis.
    pub readback_stacks: u64,
    /// No usable texture, including isolated draws that restart on the CPU.
    pub declined_stacks: u64,
    /// Accepted effect steps, not dispatches (one kernel can fuse several).
    pub gpu_steps: u64,
    /// GPU requests that accepted less than the requested run.
    pub short_runs: u64,
    /// Actual host callbacks. Consecutive callbacks can share one download.
    pub cpu_callbacks: u64,
    /// Tight synchronous texture read requests, even for declined stacks.
    /// Already included in TransferStats, never add the two together.
    pub stack_readback_bytes: u64,
    /// Full-canvas CPU fallback attempts, including failed downloads.
    pub canvas_3d: u64,
    pub canvas_adjustment: u64,
    pub canvas_hdr: u64,
    /// Runs rejected by the original Classic 3D fragment bound.
    pub classic_over_limit: u64,
    /// Of those, runs proved safe by the optional pixel depth check.
    pub classic_within_limit: u64,
    /// Of those, runs reaching dispatch after all other admission checks.
    pub classic_dispatched: u64,
    /// Submitted particle state copies, including those whose map later fails.
    pub particle_state_copies: u64,
    /// All births in those buffers, including particles no longer alive.
    pub particle_state_bytes: u64,
    /// Simulation calls returning None, which can overlap submitted copies.
    pub particle_declines: u64,
}

pub(crate) enum Canvas {
    ThreeD,
    Adjustment,
    Hdr,
}

#[derive(Default)]
pub(crate) struct Placement {
    stats: Option<Box<Mutex<PlacementStats>>>,
    classic_overlap: bool,
}

#[derive(Default)]
pub(crate) struct Stack {
    pub readback_bytes: u64,
    pub cpu_callbacks: u64,
    gpu_steps: u64,
    pub requests: u64,
    complete: u64,
}

impl Stack {
    pub fn accepted(&mut self, accepted: usize, requested: usize) {
        self.gpu_steps = self.gpu_steps.saturating_add(accepted as u64);
        self.complete += u64::from(accepted == requested);
    }
}

impl Placement {
    pub fn from_flags(trace: Option<&OsStr>, overlap: Option<&OsStr>) -> Self {
        let on = Some(OsStr::new("1"));
        let classic_overlap = overlap == on;
        Self { stats: (classic_overlap || trace == on).then(Default::default), classic_overlap }
    }

    pub fn recheck_classic(&self, fits: impl FnOnce() -> bool) -> bool {
        let admitted = self.classic_overlap && fits();
        if let Some(mut stats) = self.totals() {
            stats.classic_over_limit = stats.classic_over_limit.saturating_add(1);
            stats.classic_within_limit = stats.classic_within_limit.saturating_add(u64::from(admitted));
        }
        admitted
    }

    pub fn classic_dispatch(&self) {
        if let Some(mut stats) = self.totals() {
            stats.classic_dispatched = stats.classic_dispatched.saturating_add(1);
        }
    }

    pub fn particle_copy(&self, bytes: u64) {
        if let Some(mut stats) = self.totals() {
            stats.particle_state_copies = stats.particle_state_copies.saturating_add(1);
            stats.particle_state_bytes = stats.particle_state_bytes.saturating_add(bytes);
        }
    }

    pub fn particle_decline(&self) {
        if let Some(mut stats) = self.totals() {
            stats.particle_declines = stats.particle_declines.saturating_add(1);
        }
    }

    fn totals(&self) -> Option<std::sync::MutexGuard<'_, PlacementStats>> {
        Some(self.stats.as_ref()?.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn snapshot(&self) -> Option<PlacementStats> {
        self.totals().map(|stats| *stats)
    }

    pub fn begin(&self) -> Option<Stack> {
        self.stats.as_ref().map(|_| Stack::default())
    }

    pub fn finish(&self, stack: Stack, ready: bool) {
        let Some(mut stats) = self.totals() else { return };
        let outcome = if !ready {
            &mut stats.declined_stacks
        } else if stack.readback_bytes != 0 {
            &mut stats.readback_stacks
        } else if stack.gpu_steps == 0 {
            &mut stats.empty_stacks
        } else {
            &mut stats.resident_stacks
        };
        *outcome = outcome.saturating_add(1);
        stats.stack_readback_bytes = stats.stack_readback_bytes.saturating_add(stack.readback_bytes);
        stats.gpu_steps = stats.gpu_steps.saturating_add(stack.gpu_steps);
        stats.short_runs = stats.short_runs.saturating_add(stack.requests.saturating_sub(stack.complete));
        stats.cpu_callbacks = stats.cpu_callbacks.saturating_add(stack.cpu_callbacks);
    }

    pub fn canvas(&self, reason: Canvas) {
        let Some(mut stats) = self.totals() else { return };
        let attempts = match reason {
            Canvas::ThreeD => &mut stats.canvas_3d,
            Canvas::Adjustment => &mut stats.canvas_adjustment,
            Canvas::Hdr => &mut stats.canvas_hdr,
        };
        *attempts = attempts.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_requires_explicit_opt_in() {
        for flag in [None, Some(OsStr::new("0")), Some(OsStr::new("true"))] {
            let p = Placement::from_flags(flag, None);
            assert!(p.begin().is_none());
            p.canvas(Canvas::Hdr);
            p.particle_copy(48);
            p.particle_decline();
            assert!(p.snapshot().is_none());
        }
    }

    #[test]
    fn tracing_alone_never_retries_classic_and_later_vetoes_do_not_count_as_dispatches() {
        let on = Some(OsStr::new("1"));
        let trace = Placement::from_flags(on, None);
        assert!(!trace.recheck_classic(|| panic!("trace changed admission")));
        assert_eq!(trace.snapshot().unwrap().classic_over_limit, 1);
        let trial = Placement::from_flags(None, on);
        assert!(!trial.recheck_classic(|| false));
        assert!(trial.recheck_classic(|| true)); // later atlas refusal
        assert!(trial.recheck_classic(|| true));
        trial.classic_dispatch();
        let s = trial.snapshot().unwrap();
        assert_eq!((s.classic_over_limit, s.classic_within_limit, s.classic_dispatched), (3, 2, 1));
    }

    #[test]
    fn overlapping_stacks_keep_analysis_reads_and_declines_separate() {
        let p = Placement::from_flags(Some(OsStr::new("1")), None);
        let mut resident = p.begin().unwrap();
        let mut analysis = p.begin().unwrap();
        let mut declined = p.begin().unwrap();
        resident.requests += 1;
        resident.accepted(2, 2);
        analysis.readback_bytes = 16;
        analysis.requests += 1;
        analysis.accepted(1, 1);
        // One partial prefix, then a preflight refusal before a kernel runs.
        declined.requests += 2;
        declined.accepted(1, 3);
        declined.readback_bytes = 64;
        p.finish(p.begin().unwrap(), true);
        p.finish(declined, false);
        p.finish(analysis, true);
        p.canvas(Canvas::ThreeD);
        p.canvas(Canvas::Adjustment);
        let before = p.snapshot().unwrap();
        assert_eq!((before.declined_stacks, before.readback_stacks, before.resident_stacks), (1, 1, 0));
        assert_eq!(before.empty_stacks, 1);
        assert_eq!((before.stack_readback_bytes, before.cpu_callbacks), (80, 0));
        assert_eq!((before.canvas_3d, before.canvas_adjustment, before.canvas_hdr), (1, 1, 0));
        p.finish(resident, true);
        let after = p.snapshot().unwrap();
        assert_eq!((after.resident_stacks, after.gpu_steps, after.short_runs), (1, 4, 2));
        assert_eq!(after.stack_readback_bytes, before.stack_readback_bytes);
    }
}
