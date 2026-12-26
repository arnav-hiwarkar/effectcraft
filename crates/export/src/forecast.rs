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
        let receipt = MovieReceipt { content: content(comp), choice, probe: None, forecast: None };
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
            self.receipt.forecast = Some(WallForecast { frames_done: p.done, elapsed_seconds: elapsed, seconds_per_frame, pending_frames, predicted_wall_seconds });
        }
    }

    pub(crate) fn finish(mut self, copied: bool) -> Box<MovieReceipt> {
        if copied {
            self.receipt.choice = EncoderChoice::IntermediateCopy;
        }
        Box::new(self.receipt)
    }
}
