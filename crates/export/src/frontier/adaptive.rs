//! Publish a complete low-resolution movie before risking a larger render.
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Cancellation, Event, Outcome, Pass, Publication, Run, Status, invalid, preflight};
use crate::render_queue::RenderSettings;
use crate::{Job, JobOptions};

struct Level<'a> {
    index: usize,
    pass: Pass<'a>,
    destination: PathBuf,
    pixels: u32,
}

pub(super) fn preview<'a>(source: &Job<'a>, path: &'a str, settings: &'a RenderSettings) -> Job<'a> {
    // Preflight already refused overflow. In particular, keep both the
    // delivery stop flag and strict footage policy on every smaller movie.
    let options = JobOptions { label: source.options.label.clone(), overflow: Vec::new(), renderer: None, ..source.options };
    Job { settings, path, options, ..*source }
}

fn levels<'a>(delivery: Pass<'a>, paths: &[&'a str], settings: &'a [RenderSettings], first: Duration) -> Result<Vec<Level<'a>>, Status> {
    let index = paths.len();
    let job = &delivery.job;
    let destination = preflight(&delivery, job).map_err(|error| Status::Invalid { index, error })?;
    if job.output.resize.enabled || job.output.crop.enabled || job.options.hardware.is_some() {
        return Err(Status::Invalid { index, error: invalid("adaptive previews require uncropped movies without fixed resize or an external encoder") });
    }
    let comp = job.project.comp(job.comp).ok_or(Status::Failed(crate::ExportError::NoComp))?;
    let mut names = HashSet::from([destination.to_string_lossy().to_lowercase()]);
    let mut levels = Vec::with_capacity(index + 1);
    let full = crate::output_size(comp, job.settings, job.output);
    let mut previous = (0, 0);
    for (index, (&path, settings)) in paths.iter().zip(settings).enumerate() {
        let pass = Pass { job: preview(job, path, settings), estimate: first };
        let destination = preflight(&pass, job).map_err(|error| Status::Invalid { index, error })?;
        if !names.insert(destination.to_string_lossy().to_lowercase()) {
            return Err(Status::Invalid { index, error: invalid("each movie needs a different destination") });
        }
        let (w, h) = crate::output_size(comp, settings, job.output);
        if w <= previous.0 || h <= previous.1 || w >= full.0 || h >= full.1 {
            return Err(Status::Invalid { index, error: invalid("each adaptive preview must increase both coded dimensions") });
        }
        previous = (w, h);
        levels.push(Level { index, pass, destination, pixels: w * h });
    }
    // Without crop or resize both sides are bounded by the composition limit.
    levels.push(Level { index, pass: delivery, destination, pixels: full.0 * full.1 });
    Ok(levels)
}

#[derive(Clone, Copy, Default)]
struct Measurement {
    cost: Duration,
    pixels: u32,
}

impl Measurement {
    // First price the whole movie by area. Once two points exist, scale
    // only the marginal cost, so e.g. audio is not charged four times.
    fn forecast(self, previous: Self, next: u32) -> Duration {
        let extra = self.cost.saturating_sub(previous.cost).as_nanos();
        let nanos = extra.saturating_mul(u128::from(next - self.pixels)).div_ceil(u128::from(self.pixels - previous.pixels));
        let increment = u64::try_from(nanos).map_or(Duration::MAX, Duration::from_nanos);
        self.cost.max(previous.cost).saturating_add(increment)
    }
}

impl Run<'_> {
    async fn adaptive(&mut self, mut levels: Vec<Level<'_>>, published: &mut Vec<Publication>) -> Result<(), Status> {
        let mut previous = Measurement::default();
        loop {
            let Level { index, pass, destination, pixels } = levels.remove(0);
            let started = self.start.elapsed();
            let receipt = self.export(index, pass, &destination, None, None, None).await?;
            let cost = receipt.elapsed.saturating_sub(started);
            let delivered = levels.is_empty();
            self.record(receipt, published, delivered)?;
            if delivered {
                return Ok(());
            }

            let remaining = self.remaining(&levels[0].pass.job)?;
            let current = Measurement { cost, pixels };
            let price = |level: &Level<'_>| level.pass.estimate.max(current.forecast(previous, level.pixels));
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
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let index = preview_paths.len();
    let mut published = Vec::new();
    let status = async {
        run.remaining(&delivery.job)?;
        if !(1..=4).contains(&index) {
            return Err(Status::Invalid { index, error: invalid("adaptive export needs one to four preview paths") });
        }
        let settings: Vec<_> = (1..=index)
            .rev()
            .map(|shift| {
                let mut settings = delivery.job.settings.clone();
                settings.resolution /= f64::from(1_u32 << shift);
                settings
            })
            .collect();
        let ladder = levels(delivery, preview_paths, &settings, first_estimate)?;
        run.adaptive(ladder, &mut published).await
    }
    .await;
    run.finish(status.err().unwrap_or(Status::Delivered), index, published)
}
