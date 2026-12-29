//! Optional diagnostics for the GPU compositing walk. Keep the observation local
//! to one stack until finish: context-wide transfer deltas mix concurrent frames.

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
}

pub(crate) enum Canvas {
    ThreeD,
    Adjustment,
    Hdr,
}

#[derive(Default)]
pub(crate) struct Placement(Option<Box<Mutex<PlacementStats>>>);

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
    pub fn from_flag(flag: Option<&OsStr>) -> Self {
        Self((flag == Some(OsStr::new("1"))).then(Default::default))
    }

    fn totals(&self) -> Option<std::sync::MutexGuard<'_, PlacementStats>> {
        Some(self.0.as_ref()?.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn snapshot(&self) -> Option<PlacementStats> {
        self.totals().map(|stats| *stats)
    }

    pub fn begin(&self) -> Option<Stack> {
        self.0.as_ref().map(|_| Stack::default())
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
            let p = Placement::from_flag(flag);
            assert!(p.begin().is_none());
            p.canvas(Canvas::Hdr);
            assert!(p.snapshot().is_none());
        }
    }

    #[test]
    fn overlapping_stacks_keep_analysis_reads_and_declines_separate() {
        let p = Placement::from_flag(Some(OsStr::new("1")));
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
