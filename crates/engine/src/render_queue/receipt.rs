//! Evidence belongs to the individual dispatch, even when a later segment fails.

use std::sync::Arc;

use effectcraft_project::render_queue::{Delivery, ExportReceipt, OutputFormat, OutputOutcome, OutputState, RenderTiming};

use super::{CANCELLED, ExportResult, without_pauses};

pub(super) fn record(outcome: &mut OutputOutcome, result: &mut Result<ExportResult, String>, format: OutputFormat, delivery: Delivery, paused: f64) {
    outcome.state = match result {
        Ok(res) => {
            // Adjust once, before the first result is also retained as last_timing.
            if let Some(timing) = res.timing.as_mut() {
                without_pauses(timing, paused);
            }
            outcome.file = Some(res.path.clone());
            outcome.bytes = Some(res.bytes);
            outcome.frames_done = res.frames;
            outcome.receipt = Some(Arc::new(ExportReceipt {
                format,
                width: res.width,
                height: res.height,
                audio: res.audio,
                delivery,
                busiest_stage: res.timing.as_ref().and_then(RenderTiming::busiest_stage),
                timing: res.timing.clone(),
            }));
            OutputState::Done
        }
        Err(e) if e.as_str() == CANCELLED => OutputState::UserStopped,
        Err(e) => OutputState::Failed(e.clone()),
    };
}
