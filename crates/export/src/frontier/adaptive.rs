//! Publish a complete low-resolution movie before risking a larger render.
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Cancellation, Event, Outcome, Pass, Publication, Run, Status, invalid, preflight};
use crate::render_queue::{FieldRender, RenderSettings};
use crate::{Job, JobOptions};

struct Level<'a> {
    index: usize,
    pass: Pass<'a>,
    destination: PathBuf,
    samples: u64,
}

pub(super) fn preview<'a>(source: &Job<'a>, path: &'a str, settings: &'a RenderSettings) -> Job<'a> {
    // Preflight already refused overflow. In particular, keep both the
    // delivery stop flag and strict footage policy on every smaller movie.
    let options = JobOptions { label: source.options.label.clone(), overflow: Vec::new(), renderer: None, ..source.options };
    Job { settings, path, options, ..*source }
}

/// Smallest to largest, with a separate full-cadence delivery. The first
/// proxy may explicitly omit odd samples. No interpolation is implied.
pub struct ProxyLadder<'a> {
    pub paths: &'a [&'a str],
    pub first_estimate: Duration,
    pub half_rate_first: bool,
}

fn half_rate(job: &Job<'_>) -> Option<RenderSettings> {
    let comp = job.project.comp(job.comp)?;
    let count = job.settings.frame_count(comp);
    let (start, end) = job.settings.span(comp);
    if comp.preserve_frame_rate
        || job.settings.field_render != FieldRender::Off
        || count > 65_536
        || !count.is_multiple_of(2)
        || job.settings.frame_time(comp, 0) != start
        || job.settings.frame_time(comp, count) != end
    {
        return None;
    }
    super::held::settings_at_stride(job, comp, 2)
}

fn samples(index: usize, (w, h): (u32, u32), frames: u64) -> Result<u64, Status> {
    (u64::from(w) * u64::from(h)).checked_mul(frames).ok_or_else(|| Status::Invalid { index, error: invalid("proxy sample count overflow") })
}

fn levels<'a>(delivery: Pass<'a>, ladder: ProxyLadder<'a>, settings: &'a [RenderSettings], destination: PathBuf) -> Result<Vec<Level<'a>>, Status> {
    let ProxyLadder { paths, first_estimate, .. } = ladder;
    let index = paths.len();
    let job = &delivery.job;
    if job.output.resize.enabled || job.output.crop.enabled || job.options.hardware.is_some() {
        return Err(Status::Invalid { index, error: invalid("adaptive previews require uncropped movies without fixed resize or an external encoder") });
    }
    let comp = job.project.comp(job.comp).ok_or(Status::Failed(crate::ExportError::NoComp))?;
    let mut names = HashSet::from([destination.to_string_lossy().to_lowercase()]);
    let mut levels = Vec::with_capacity(index + 1);
    let full = crate::output_size(comp, job.settings, job.output);
    let mut previous = (0, 0);
    for (index, (&path, settings)) in paths.iter().zip(settings).enumerate() {
        let pass = Pass { job: preview(job, path, settings), estimate: first_estimate };
        let destination = preflight(&pass, job).map_err(|error| Status::Invalid { index, error })?;
        if !names.insert(destination.to_string_lossy().to_lowercase()) {
            return Err(Status::Invalid { index, error: invalid("each movie needs a different destination") });
        }
        let (w, h) = crate::output_size(comp, settings, job.output);
        if w <= previous.0 || h <= previous.1 || w >= full.0 || h >= full.1 {
            return Err(Status::Invalid { index, error: invalid("each adaptive preview must increase both coded dimensions") });
        }
        previous = (w, h);
        let samples = samples(index, (w, h), settings.frame_count(comp))?;
        levels.push(Level { index, pass, destination, samples });
    }
    let samples = samples(index, full, job.settings.frame_count(comp))?;
    levels.push(Level { index, pass: delivery, destination, samples });
    Ok(levels)
}

#[derive(Clone, Copy, Default)]
struct Measurement {
    cost: Duration,
    samples: u64,
}

impl Measurement {
    // First price the whole movie by coded pixel samples. Once two points exist, scale
    // only the marginal cost, so e.g. audio is not charged four times.
    fn forecast(self, previous: Self, next: u64) -> Duration {
        let extra = self.cost.saturating_sub(previous.cost).as_nanos();
        let nanos = extra.saturating_mul(u128::from(next - self.samples)).div_ceil(u128::from(self.samples - previous.samples));
        let increment = u64::try_from(nanos).map_or(Duration::MAX, Duration::from_nanos);
        self.cost.max(previous.cost).saturating_add(increment)
    }
}

impl Run<'_> {
    async fn adaptive(&mut self, mut levels: Vec<Level<'_>>, published: &mut Vec<Publication>) -> Result<(), Status> {
        let mut previous = Measurement::default();
        loop {
            let Level { index, pass, destination, samples } = levels.remove(0);
            let started = self.start.elapsed();
            // Each level proves its own poses and shutter sample counts.
            // Nothing drawn at a smaller scale can supply the delivery.
            let receipt = self.export(index, pass, &destination, None, Some(super::Sharing::WithinMovie), None).await?;
            let cost = receipt.elapsed.saturating_sub(started);
            let delivered = levels.is_empty();
            self.record(receipt, published, delivered)?;
            if delivered {
                return Ok(());
            }

            let remaining = self.remaining(&levels[0].pass.job)?;
            let current = Measurement { cost, samples };
            let price = |level: &Level<'_>| level.pass.estimate.max(current.forecast(previous, level.samples));
            let slot = levels.iter().rposition(|level| price(level) <= remaining).ok_or(Status::NotAdmitted { estimate: price(&levels[0]), remaining })?;
            levels[slot].pass.estimate = price(&levels[slot]);
            previous = current;
            // Never spend remaining time on a downgrade.
            levels.drain(..slot);
        }
    }
}

/// Publish the smallest preview first, then jump to the largest resolution
/// projected to fit. Give one to four fresh paths in increasing order. Two
/// paths mean quarter and half the delivery render scale on each axis.
/// All levels use the requested sample clock, span, output module and audio.
/// Use the same stable inputs and directories as [super::export_frontier_async].
/// No crop, fixed resize or external encoder. Coded sizes must strictly grow.
///
/// Supply positive wall-time estimates for the first preview and delivery.
/// The first is also a minimum for intermediate levels. After each link,
/// reprice remaining movies by measured time per additional coded pixel. This heuristic
/// cannot guarantee an on-time publication. A smaller movie never fulfills
/// delivery. Indices in events and receipts can skip unused preview paths.
pub async fn export_adaptive_async(
    preview_paths: &[&str],
    first_estimate: Duration,
    delivery: Pass<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    let ladder = ProxyLadder { paths: preview_paths, first_estimate, half_rate_first: false };
    export_proxy_async(ladder, delivery, budget, cancel, notify).await
}

/// As [export_adaptive_async], optionally sampling only even pictures on
/// the first rung. This knowingly loses motion and one-frame events. Require
/// a progressive, frame-aligned even span of at most 65,536 pictures and a
/// resulting rate of at least 1 fps. Recheck every retained source tick.
pub async fn export_proxy_async(
    ladder: ProxyLadder<'_>,
    delivery: Pass<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let index = ladder.paths.len();
    let mut published = Vec::new();
    let status = async {
        run.remaining(&delivery.job)?;
        if !(1..=4).contains(&index) {
            return Err(Status::Invalid { index, error: invalid("adaptive export needs one to four preview paths") });
        }
        let destination = preflight(&delivery, &delivery.job).map_err(|error| Status::Invalid { index, error })?;
        let mut settings: Vec<_> = (1..=index)
            .rev()
            .map(|shift| {
                let mut settings = delivery.job.settings.clone();
                settings.resolution /= f64::from(1_u32 << shift);
                settings
            })
            .collect();
        if ladder.half_rate_first {
            let half = half_rate(&delivery.job).ok_or_else(|| Status::Invalid {
                index: 0,
                error: invalid("half-rate proxy needs an even, aligned progressive span of at most 65536 frames and an adjustable rate of at least 2 fps"),
            })?;
            settings[0].frame_rate = half.frame_rate;
        }
        let ladder = levels(delivery, ladder, &settings, destination)?;
        run.adaptive(ladder, &mut published).await
    }
    .await;
    run.finish(status.err().unwrap_or(Status::Delivered), index, published)
}
