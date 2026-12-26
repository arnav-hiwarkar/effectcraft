//! Evidence belongs to the individual dispatch, even when a later segment fails.

use std::sync::Arc;

use effectcraft_project::render_queue::{Delivery, ExportReceipt, FrameForecast, OutputFormat, OutputOutcome, OutputState, RenderTiming};

use super::{CANCELLED, ExportResult, without_pauses};

/// Constant space per active segment. The first nonzero callback includes
/// setup, so only the interval after that callback sets the projected rate.
#[derive(Default)]
pub(super) struct Progress {
    total: u64,
    last: u64,
    start: Option<(u64, f64)>,
    forecast: Option<FrameForecast>,
    complete: Option<f64>,
}

impl Progress {
    pub(super) fn observe(&mut self, done: u64, total: u64, elapsed: f64) -> Option<f64> {
        if self.total != total || done < self.last || done > total {
            *self = Self { total, ..Self::default() };
        }
        if done == 0 || done > total || !elapsed.is_finite() || elapsed < 0.0 {
            return None;
        }
        self.last = done;
        if done == total {
            self.complete.get_or_insert(elapsed);
            return None;
        }
        let (first, setup) = *self.start.get_or_insert((done, elapsed));
        if done <= first || elapsed <= setup {
            return None;
        }
        let remaining = (elapsed - setup) / (done - first) as f64 * (total - done) as f64;
        let predicted_seconds = elapsed + remaining;
        if !predicted_seconds.is_finite() {
            return None;
        }
        if done >= total.div_ceil(8) {
            self.forecast.get_or_insert(FrameForecast { frames_done: done, elapsed_seconds: elapsed, predicted_seconds });
        }
        Some(remaining)
    }

    pub(super) fn record(self, outcome: &mut OutputOutcome, result: &mut Result<ExportResult, String>, format: OutputFormat, delivery: Delivery, paused: f64) {
        outcome.state = match result {
            Ok(res) => {
                // Adjust once, before the first result is also retained as last_timing.
                if let Some(timing) = res.timing.as_mut() {
                    without_pauses(timing, paused);
                }
                outcome.file = Some(res.path.clone());
                outcome.bytes = Some(res.bytes);
                outcome.frames_done = res.frames;
                let measured = delivery != Delivery::Staged && res.frames == self.total;
                outcome.receipt = Some(Arc::new(ExportReceipt {
                    format,
                    width: res.width,
                    height: res.height,
                    audio: res.audio,
                    delivery,
                    forecast: if measured { self.forecast } else { None },
                    frames_complete_seconds: if measured { self.complete } else { None },
                    busiest_stage: res.timing.as_ref().and_then(RenderTiming::busiest_stage),
                    timing: res.timing.clone(),
                }));
                OutputState::Done
            }
            Err(e) if e.as_str() == CANCELLED => OutputState::UserStopped,
            Err(e) => OutputState::Failed(e.clone()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::Progress;

    #[test]
    fn startup_is_paid_once_and_a_late_slowdown_does_not_rewrite_the_forecast() {
        let mut progress = Progress::default();
        assert_eq!(progress.observe(1, 16, 11.0), None);
        assert_eq!(progress.observe(1, 16, 11.0), None);
        let early = progress.observe(4, 16, 14.0).unwrap();
        let forecast = progress.forecast.unwrap();
        assert!(early < 14.0 / 4.0 * 12.0);
        assert_eq!(forecast.predicted_seconds, forecast.elapsed_seconds + early);
        let late = progress.observe(12, 16, 32.0).unwrap();
        assert!(32.0 + late > forecast.predicted_seconds);
        assert_eq!(progress.observe(16, 16, 40.0), None);
        let at_completion = progress.complete.unwrap();
        assert_eq!(progress.observe(16, 16, 44.0), None);
        assert_eq!(progress.complete, Some(at_completion));
        assert_eq!(progress.forecast, Some(forecast));
    }

    #[test]
    fn reset_counts_and_revised_totals_cannot_reuse_an_old_forecast() {
        for (done, total) in [(1, 12), (5, 15)] {
            let mut progress = Progress::default();
            assert!(progress.observe(2, 12, 1.0).is_none());
            assert!(progress.observe(4, 12, 2.0).is_some());
            assert!(progress.forecast.is_some());
            assert_eq!(progress.observe(done, total, 3.0), None);
            assert!(progress.forecast.is_none());
            assert_eq!(progress.observe(total, total, 4.0), None);
            assert!(progress.forecast.is_none());
        }
    }
}
