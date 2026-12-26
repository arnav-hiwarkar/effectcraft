//! Optional offline measurements for repeated exports of one immutable job.
use std::time::{Duration, Instant};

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
    wall: Duration,
    cold_input: Duration,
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
    /// Actual encoder submissions served by the first trial's reference cache.
    pub shared_frames: u64,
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
        // A future delivery needs its own inputs. Restore setup and render
        // busy time to the warm trial, without assuming encoder overlap.
        let overhead = trial.wall.saturating_sub(Duration::from_micros(work)).checked_add(trial.cold_input)?.max(Duration::from_micros(1));
        Some(Forecast { setting: trial.setting, issued, expires, curves, overhead, margin })
    }
}

/// Render and pack once, then measure three independent encodes and full
/// decodes privately beside the intended output. Later trials reuse only
/// the first audited inputs. No trial is published to the requested path.
/// Supply the most restrictive class present anywhere in the movie.
pub async fn calibrate_async<'a>(
    source: &'a Job<'a>,
    class: Class,
    cache_bytes: usize,
    budget: Duration,
    cancel: &Cancellation,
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
    let mut trials = Vec::new();
    run.remaining(source)?;
    let setup = Instant::now();
    let pictures = Pictures::new(source, cache_bytes, true).ok_or_else(unsupported)?;
    let setup_time = setup.elapsed();
    let mut cold_input = None;
    for preset in [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality] {
        run.remaining(source)?;
        let before = Instant::now();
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
        let review =
            Review { floors: &floors, groups: &groups, budget: Budget { max_bits: u64::MAX, max_encode_us: u64::MAX }, limits: &limits, previous: None };
        let receipt = run.export(trials.len(), pass, &target, None, Some(super::super::Sharing::Across(&pictures)), Some(review)).await?;
        let wall = before.elapsed();
        let encode = receipt.report.timing.encode_seconds.ok_or_else(unsupported)?;
        // The first trial's wall already includes rendering. Setup was
        // measured outside the loop and must be priced for every preset.
        let charge = match cold_input {
            Some(cost) => cost,
            None => {
                let render = Duration::try_from_secs_f64(receipt.report.timing.render_seconds).map_err(|_| unsupported())?;
                cold_input = Some(setup_time.saturating_add(render));
                setup_time
            }
        };
        trials.push(Trial {
            setting: Setting::read(&output).ok_or_else(unsupported)?,
            samples: receipt.observations,
            wall,
            cold_input: charge,
            encode_us: (encode * 1_000_000.0).ceil() as u64,
        });
    }
    run.remaining(source)?;
    Ok(Profile { source, started, groups, trials, elapsed: started.elapsed(), shared_frames: pictures.hits() })
}
