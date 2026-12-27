//! Optional offline measurements for repeated exports of one immutable job.
use std::time::{Duration, Instant};

use super::super::audit::{TrialAudit, TrialCache};
use super::super::{Cancellation, Observation, Pass, Pictures, Run, Stage, Status, fresh_path, invalid, preflight};
use super::{Floor, Forecast, MAX_GROUPS, Request, Review, Setting, layout};
use crate::jnd::Class;
use crate::plan::ExportPlan;
use crate::render_queue::{H264Preset, OutputFormat};
use crate::shot::{Budget, GopCap, RdPoint, ShotCurve};
use crate::{Job, JobOptions, OutputModule};

struct Trial {
    setting: Setting,
    samples: Vec<Observation>,
    overhead: Duration,
    encode_us: u64,
}

/// A short-lived table of actual whole-movie encodes. Borrows the source
/// project so edits cannot silently reuse old observations. Keep the same
/// renderer, machine, storage and load regime while using the table.
pub struct Profile<'a> {
    source: &'a Job<'a>,
    started: Instant,
    groups: Vec<GopCap>,
    trials: Vec<Trial>,
    /// Cost of all trials, separate from any later export deadline.
    pub elapsed: Duration,
    /// Encoder inputs actually consumed from an earlier trial of this profile.
    pub shared_frames: u64,
    /// Whole decodes avoided by exact comparison with the preceding trial.
    pub reused_audits: usize,
    cold_overhead: Duration,
}

impl Profile<'_> {
    /// Use as the predictor in [super::Ranking] with one shot per GOP.
    /// Expiry runs from the first trial, never from the time of lookup.
    /// Require the measured peak to fit each requested shot limit as well.
    pub fn forecast(&self, request: Request<'_, '_>, valid_for: Duration, margin: Duration, max_error: &[u8]) -> Option<Forecast> {
        let issued = Instant::now();
        let expires = self.started.checked_add(valid_for)?;
        let job = request.job;
        if issued >= expires
            || margin.is_zero()
            || !std::ptr::eq(job.project, self.source.project)
            || job.comp != self.source.comp
            || job.output.bitrate_kbps != self.source.output.bitrate_kbps
            || job.options.renderer.is_some()
            || !Pictures::compatible(job, self.source)
            || max_error.len() != self.groups.len()
            || Setting::read(job.output)? != request.setting
        {
            return None;
        }
        let trial = self.trials.iter().find(|trial| trial.setting == request.setting)?;
        // The encoder reports only total work. Distribute it for the additive
        // budget without rounding down or inventing per-GOP timing observations.
        let count = trial.samples.len() as u64;
        let work = trial.encode_us.max(count);
        let mut start = 0;
        let mut curves = Vec::with_capacity(self.groups.len());
        for (i, (cap, sample)) in self.groups.iter().zip(&trial.samples).enumerate() {
            if sample.peak_error > max_error[i] {
                return None;
            }
            let point = RdPoint {
                qp_base: 0,
                preset: trial.setting.codes().1,
                estimated_gop_bits: vec![sample.video_bits],
                estimated_encode_us: work / count + u64::from((i as u64) < work % count),
                estimated_distortion: sample.loss,
            };
            curves.push(ShotCurve { frames: start..cap.end, alternatives: vec![point] });
            start = cap.end;
        }
        // A later delivery starts without the private calibration cache.
        let overhead = trial.overhead.max(self.cold_overhead).max(Duration::from_micros(1));
        Some(Forecast { setting: trial.setting, issued, expires, curves, overhead, margin })
    }
}

/// Measure all three presets privately beside the intended output. This costs
/// three independent renders, encodes and full decodes. Use only when that
/// cost is justified separately. No trial is published to the requested path.
/// Supply the most restrictive class present anywhere in the movie.
pub async fn calibrate_async<'a>(
    source: &'a Job<'a>,
    class: Class,
    cache_bytes: usize,
    budget: Duration,
    cancel: &Cancellation,
) -> Result<Profile<'a>, Status> {
    calibrate(source, class, cache_bytes, budget, cancel, false).await
}

/// Opt in to one complete set of encoder inputs for the three independent
/// preset encodes. Require full input hits on both later trials. Within
/// spare cache space, identical decoder calls can reuse a completed audit.
/// Keep the first trial's non-encode cost as a floor in cold forecasts.
pub async fn calibrate_shared_async<'a>(
    source: &'a Job<'a>,
    class: Class,
    cache_bytes: usize,
    budget: Duration,
    cancel: &Cancellation,
) -> Result<Profile<'a>, Status> {
    calibrate(source, class, cache_bytes, budget, cancel, true).await
}

async fn calibrate<'a>(
    source: &'a Job<'a>,
    class: Class,
    cache_bytes: usize,
    budget: Duration,
    cancel: &Cancellation,
    share: bool,
) -> Result<Profile<'a>, Status> {
    let started = Instant::now();
    let mut run = Run { start: started, budget, cancel, notify: &mut |_| true };
    run.remaining(source)?;
    let unsupported = || Status::Failed(invalid("preset calibration requires a bounded silent generated CPU H.264 movie"));
    if source.output.format != OutputFormat::H264
        || crate::wants_audio(source)
        || source.options.renderer.is_some()
        || !source.options.strict_footage
        || source.sink.is_some()
        || source.options.staged_timeline
        || source.options.storage.is_some()
        || !source.options.overflow.is_empty()
    {
        return Err(unsupported());
    }
    let plan = ExportPlan::compile(source).map_err(Status::Failed)?;
    let interval = u64::from(source.output.keyint(plan.rate().as_f64()));
    if interval == 0 || plan.frames().div_ceil(interval) > MAX_GROUPS as u64 {
        return Err(unsupported());
    }
    let mut groups = Vec::new();
    let mut floors = Vec::new();
    let mut start = 0;
    while start < plan.frames() {
        let end = (start + interval).min(plan.frames());
        groups.push(GopCap { end, max_bits: u64::MAX });
        floors.push(Floor { frames: start..end, class, missing_loss: u64::MAX, max_loss: u64::MAX });
        start = end;
    }
    layout(source, &floors, &groups).ok_or_else(unsupported)?;
    let limits = vec![u8::MAX; groups.len()];
    let destination = fresh_path(source.path).map_err(Status::Failed)?;
    let mut trials: Vec<Trial> = Vec::new();
    let mut cache = TrialCache::default();
    let mut retained = None;
    let mut shared_frames = 0;
    let mut cold_overhead = Duration::ZERO;
    for preset in [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality] {
        run.remaining(source)?;
        let before = Instant::now();
        let pictures = match retained.take() {
            Some(pictures) => pictures,
            None => Pictures::new(source, cache_bytes, true).ok_or_else(unsupported)?,
        };
        let scratch = Stage::new(&destination).map_err(Status::Failed)?;
        let output = OutputModule { h264_preset: preset, ..source.output.clone() };
        let options = JobOptions {
            strict_footage: true,
            stop: source.options.stop,
            cache_budget: source.options.cache_budget,
            free_memory: source.options.free_memory,
            recent_free_memory: source.options.recent_free_memory,
            ..Default::default()
        };
        let job = Job { path: &scratch.movie, output: &output, options, ..*source };
        let pass = Pass { job, estimate: Duration::from_nanos(1) };
        let target = preflight(&pass, source).map_err(Status::Failed)?;
        let hits = cache.hits;
        let review = Review {
            floors: &floors,
            groups: &groups,
            budget: Budget { max_bits: u64::MAX, max_encode_us: u64::MAX },
            limits: &limits,
            previous: None,
            history: None,
            trial: share.then_some(TrialAudit {
                cache: &mut cache,
                last: trials.last().map(|trial| trial.samples.as_slice()),
                retain: preset != H264Preset::Quality,
            }),
        };
        let receipt = run.export(trials.len(), pass, &target, None, Some(super::super::Sharing::Across(&pictures)), Some(review)).await?;
        let encode = receipt.report.timing.encode_seconds.ok_or_else(unsupported)?;
        let wall = before.elapsed();
        let encode_us = (encode * 1_000_000.0).ceil() as u64;
        let mut overhead = wall.saturating_sub(Duration::from_micros(encode_us));
        if share {
            if trials.is_empty() {
                cold_overhead = overhead;
            } else if receipt.shared_frames != plan.frames() {
                return Err(Status::Failed(invalid("incomplete shared calibration inputs")));
            }
            // A cold delivery still needs the omitted decode. Carry the
            // measured floor through consecutive equivalent trials.
            if cache.hits > hits {
                overhead = overhead.max(trials.last().ok_or_else(unsupported)?.overhead);
            }
            shared_frames += receipt.shared_frames;
            retained = Some(pictures);
        }
        trials.push(Trial { setting: Setting::read(&output).ok_or_else(unsupported)?, samples: receipt.observations, overhead, encode_us });
    }
    run.remaining(source)?;
    drop(retained);
    Ok(Profile { source, started, groups, trials, elapsed: started.elapsed(), shared_frames, reused_audits: cache.hits, cold_overhead })
}
