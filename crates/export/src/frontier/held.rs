//! A lower constant sample rate only where every skipped pose is proved
//! identical to the retained one. Never interpolate or guess between probes.
use std::time::{Duration, Instant};

use effectcraft_time::FrameRate;

use super::adaptive::preview;
use super::{Cancellation, Event, Outcome, Pass, Publication, Run, Status, invalid, preflight};
use crate::cert::ExactBatch;
use crate::{Comp, Job, OutputFormat, RenderSettings};

/// A separate full-resolution MOV preview. The estimate must cover the
/// slowest accepted stride. The caller agrees to a reduced frame rate in
/// this file only. No lower than one sample per second.
pub struct HeldPreview<'a> {
    pub path: &'a str,
    /// Minimum number of original frames represented by one sample, 2..=64.
    pub min_stride: u32,
    pub estimate: Duration,
}

pub(super) fn settings_at_stride(job: &Job<'_>, comp: &Comp, stride: u64) -> Option<RenderSettings> {
    let rate = job.settings.rate(comp);
    let slower = FrameRate::new(rate.num, rate.den.checked_mul(i64::try_from(stride).ok()?)?);
    if slower.num < slower.den || slower.den > i64::from(u32::MAX) {
        return None;
    }
    let settings = RenderSettings { frame_rate: Some(slower), ..job.settings.clone() };
    let count = job.settings.frame_count(comp) / stride;
    if settings.rate(comp) != slower || settings.frame_count(comp) != count {
        return None;
    }
    // Compare actual sampled ticks, including the exclusive end. This also
    // catches a clock that rounds a fractional custom span differently.
    (0..=count).all(|k| settings.frame_time(comp, k) == job.settings.frame_time(comp, k * stride)).then_some(settings)
}

impl Run<'_> {
    fn compact_settings(&self, job: &Job<'_>, min_stride: u32) -> Result<Option<RenderSettings>, Status> {
        let comp = job.project.comp(job.comp).ok_or(Status::Failed(crate::ExportError::NoComp))?;
        let count = job.settings.frame_count(comp);
        let (start, end) = job.settings.span(comp);
        if !matches!(job.output.format, OutputFormat::Uncompressed | OutputFormat::ProRes)
            || comp.preserve_frame_rate
            || count > 65_536
            || job.settings.frame_time(comp, 0) != start
            || job.settings.frame_time(comp, count) != end
        {
            return Ok(None);
        }
        let first = job.settings.first_frame(comp).unsigned_abs();
        let mut strides: Vec<_> = (u64::from(min_stride)..=64).rev().filter(|&s| count.is_multiple_of(s) && first.is_multiple_of(s)).collect();
        for base in (0..count).step_by(64) {
            self.remaining(job)?;
            if strides.is_empty() {
                return Ok(None);
            }
            let frames: Vec<_> = (base..count.min(base + 64)).collect();
            // Class numbers are local. Include the previous batch's last
            // picture as slot zero, or a cut exactly on the seam disappears.
            let Some(batch) = ExactBatch::new(job, base.checked_sub(1), &frames) else { return Ok(None) };
            if batch.slots.len() != frames.len() {
                return Ok(None);
            }
            let mut last = 0;
            for (k, slot) in frames.into_iter().zip(batch.slots) {
                if slot != last {
                    strides.retain(|&s| k.is_multiple_of(s));
                }
                last = slot;
            }
        }
        Ok(strides.into_iter().find_map(|s| settings_at_stride(job, comp, s)))
    }

    async fn held(&mut self, offer: HeldPreview<'_>, delivery: Pass<'_>, published: &mut Vec<Publication>) -> Result<(), Status> {
        let job = &delivery.job;
        self.remaining(job)?;
        let target = preflight(&delivery, job).map_err(|error| Status::Invalid { index: 1, error })?;
        if !(2..=64).contains(&offer.min_stride) || offer.estimate.is_zero() {
            return Err(Status::Invalid { index: 0, error: invalid("expected a positive preview estimate and a minimum stride from 2 to 64") });
        }
        if offer.estimate <= self.remaining(job)?
            && let Some(settings) = self.compact_settings(job, offer.min_stride)?
        {
            let pass = Pass { job: preview(job, offer.path, &settings), estimate: offer.estimate };
            let path = preflight(&pass, job).map_err(|error| Status::Invalid { index: 0, error })?;
            if path.to_string_lossy().to_lowercase() == target.to_string_lossy().to_lowercase() {
                return Err(Status::Invalid { index: 0, error: invalid("each movie needs a different destination") });
            }
            let receipt = self.export(0, pass, &path, None, None, None).await?;
            self.record(receipt, published, false)?;
        }
        let receipt = self.export(1, delivery, &target, None, None, None).await?;
        self.record(receipt, published, true)
    }
}

/// Try a full-size held preview before the original delivery. Restricted
/// to generated, native-size RGB art with independent MOV pictures. Scan
/// every original sample under the same deadline. Skip the preview if its
/// timing or scene cannot be proved, or if its initial estimate cannot fit.
/// Index 0 is always the optional preview and 1 is the unchanged delivery.
/// See [super::export_frontier_async] for directory and input requirements.
pub async fn export_held_async(
    offer: HeldPreview<'_>,
    delivery: Pass<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let mut published = Vec::new();
    let status = run.held(offer, delivery, &mut published).await;
    run.finish(status.err().unwrap_or(Status::Delivered), 1, published)
}
