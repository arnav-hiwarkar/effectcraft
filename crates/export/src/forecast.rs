//! Movie wall-time forecasts use the job's own progress, never a nominal
//! hardware frame rate. Freeze one observation before the last callback.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use effectcraft_project::render_queue::{EncoderChoice, MovieContent, MovieReceipt, WallForecast};
use effectcraft_project::{Comp, LayerSource};

use crate::hardware::{InputTraffic, Receipt};
use crate::{Cx, Progress};

/// A structural hint, not a claim that graphics are static or that footage
/// needs a decode at every tick. Bound inspection even on large nested jobs.
fn content(comp: &Comp) -> MovieContent {
    if comp.layers.len() > 64 {
        return MovieContent::Composite;
    }
    let mut class = MovieContent::Graphics;
    for layer in comp.layers.iter().filter(|layer| layer.has_video()) {
        if layer.is_3d() || layer.effects().is_some_and(|effects| effects.groups().next().is_some()) {
            return MovieContent::Composite;
        }
        match layer.source {
            LayerSource::Comp { .. } | LayerSource::Model { .. } | LayerSource::Primitive { .. } => return MovieContent::Composite,
            LayerSource::Footage { .. } => class = MovieContent::Footage,
            LayerSource::Text if class == MovieContent::Graphics => class = MovieContent::Text,
            _ => {}
        }
    }
    class
}

pub(crate) struct Movie {
    receipt: MovieReceipt,
    traffic: Option<Arc<InputTraffic>>,
    anchor: Option<(u64, f64)>,
    callbacks: f64,
}

impl Movie {
    pub(crate) fn new(cx: &Cx<'_>, comp: &Comp) -> Self {
        let choice = if !crate::hardware::takes(cx.output.format) {
            EncoderChoice::BuiltInFormat
        } else if cx.options.hardware.is_some() {
            EncoderChoice::OpenDeclined
        } else {
            EncoderChoice::BuiltInDefault
        };
        let receipt = MovieReceipt { encoder_attempt: None, content: content(comp), choice, probe: None, forecast: None };
        Self { receipt, traffic: None, anchor: None, callbacks: 0.0 }
    }

    /// The sole retry is before any progress or dispatch. Include the time
    /// already spent opening, but discard the declined provider's evidence.
    pub(crate) fn select(&mut self, provider: Option<&Receipt>, first_attempt: bool) {
        self.traffic = provider.filter(|r| r.traffic.probe.is_some()).map(|r| Arc::clone(&r.traffic));
        self.receipt.probe = self.traffic.as_ref().and_then(|t| t.probe);
        self.receipt.choice = match self.receipt.probe {
            Some(probe) if probe.checked_packets.is_some() => EncoderChoice::LiveProbeAccepted,
            Some(_) => EncoderChoice::PreparedSettingsAccepted,
            None if provider.is_some() => EncoderChoice::ExternalAccepted,
            None if !first_attempt => EncoderChoice::DeclinedBeforeDispatch,
            None => self.receipt.choice,
        };
    }

    pub(crate) fn record_attempt(&mut self, attempt: crate::render_queue::EncoderAttempt) {
        self.receipt.encoder_attempt = Some(attempt);
    }

    pub(crate) fn observing(&self) -> bool {
        self.receipt.forecast.is_none()
    }

    pub(crate) fn observe(&mut self, p: &Progress, after_callback: f64) {
        let elapsed = p.elapsed - self.callbacks;
        self.callbacks += (after_callback - p.elapsed).max(0.0);
        let delay = self.receipt.probe.map_or(0, |probe| u64::from(probe.delay_bound_frames));
        if !self.observing() || p.done <= delay || p.done >= p.total || !elapsed.is_finite() || elapsed < 0.0 {
            return;
        }
        // Do not extrapolate initial setup or the provider's pipeline fill.
        // Sample longer on timelines likely to involve varying decode or effect work.
        let (first, setup) = *self.anchor.get_or_insert((p.done, elapsed));
        let divisor = match self.receipt.content {
            MovieContent::Graphics | MovieContent::Text => 8,
            MovieContent::Footage | MovieContent::Composite => 4,
        };
        let span = p.done.saturating_sub(first);
        if span < p.total.div_ceil(divisor) || elapsed <= setup {
            return;
        }
        let seconds_per_frame = (elapsed - setup) / span as f64;
        // The delay bound only sets warmup. Estimate drain from outstanding
        // submissions at this checkpoint, never from the maximum delay.
        let pending_frames = self.traffic.as_ref().map(|traffic| traffic.pending.load(Ordering::Relaxed));
        let remaining = (p.total - p.done) as f64 + pending_frames.unwrap_or(0) as f64;
        let predicted_wall_seconds = elapsed + remaining * seconds_per_frame;
        if predicted_wall_seconds.is_finite() {
            self.receipt.forecast =
                Some(WallForecast { frames_done: p.done, elapsed_seconds: elapsed, seconds_per_frame, pending_frames, predicted_wall_seconds });
        }
    }

    pub(crate) fn finish(mut self, copied: bool) -> Box<MovieReceipt> {
        if copied {
            self.receipt.choice = EncoderChoice::IntermediateCopy;
        }
        Box::new(self.receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::{EncoderChoice, InputTraffic, Movie, MovieContent, MovieReceipt, Ordering, Progress, Receipt};
    use crate::render_queue::EncoderProbe;

    fn movie(content: MovieContent) -> Movie {
        let receipt = MovieReceipt { encoder_attempt: None, content, choice: EncoderChoice::BuiltInDefault, probe: None, forecast: None };
        Movie { receipt, traffic: None, anchor: None, callbacks: 0.0 }
    }

    #[test]
    fn a_longer_window_for_footage_captures_a_late_slowdown_without_rewriting_the_title_prediction() {
        let mut title = movie(MovieContent::Text);
        let mut footage = movie(MovieContent::Footage);
        for (done, elapsed) in [(2, 3.0), (6, 4.0), (10, 12.0)] {
            let progress = Progress { done, elapsed, total: 32 };
            title.observe(&progress, elapsed);
            footage.observe(&progress, elapsed);
        }
        let early = title.receipt.forecast.unwrap();
        let later = footage.receipt.forecast.unwrap();
        assert!(early.frames_done < later.frames_done);
        assert!(early.predicted_wall_seconds < later.predicted_wall_seconds);
    }

    #[test]
    fn the_probe_bounds_warmup_but_only_observed_pending_pictures_contribute_to_drain() {
        let mut traffic = InputTraffic::default();
        traffic.probe = Some(EncoderProbe { checked_packets: Some(3), delay_bound_frames: 8, pair_key: None });
        let provider = Receipt { traffic: traffic.into(), description: String::new(), quality_point: None };
        let mut job = movie(MovieContent::Graphics);
        job.select(Some(&provider), true);
        for (done, elapsed) in [(1, 1.0), (7, 4.0), (9, 5.0)] {
            job.observe(&Progress { done, elapsed, total: 32 }, elapsed);
        }
        assert!(job.observing());
        provider.traffic.pending.store(2, Ordering::Relaxed);
        job.observe(&Progress { done: 13, elapsed: 6.0, total: 32 }, 6.0);
        let prediction = job.receipt.forecast.unwrap();
        assert_eq!(prediction.pending_frames, Some(2));
        let no_drain = prediction.elapsed_seconds + (32 - prediction.frames_done) as f64 * prediction.seconds_per_frame;
        assert!(prediction.predicted_wall_seconds > no_drain);
        assert!(prediction.predicted_wall_seconds < no_drain + 8.0 * prediction.seconds_per_frame);
    }

    #[test]
    fn a_blocked_callback_does_not_inflate_the_forecast_and_eof_cannot_create_one() {
        let predict = |wait: f64, total| {
            let mut job = movie(MovieContent::Composite);
            job.observe(&Progress { done: 2, total, elapsed: 1.0 }, 1.0 + wait);
            job.observe(&Progress { done: 8, total, elapsed: 3.0 + wait }, 3.0 + wait);
            job.receipt.forecast
        };
        assert_eq!(predict(0.0, 16).unwrap(), predict(32.0, 16).unwrap());
        assert!(predict(0.0, 8).is_none());
    }
}
