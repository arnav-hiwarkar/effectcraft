#![doc = include_str!("arena-10.md")]

pub mod calibration;
mod delivery;
#[cfg(test)]
mod probe_tests;

use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use effectcraft_project::{FrameBlend, LayerSource};

use super::audit::{History, Review};
use super::{Audit, Cancellation, Event, Outcome, Pass, Pictures, Publication, Run, Status, invalid, preflight};
use crate::jnd::Class;
use crate::plan::ExportPlan;
use crate::render_queue::{H264Preset, OutputFormat, RateControlMode};
use crate::shot::{Budget, GopCap, ShotCurve, ShotLayout};
use crate::{Job, OutputModule};

// At most 36 forecasts and eight additional continuous exports. Keep only
// the current round's scores and losses. Audits also retain bounded evidence.
const MAX_PREVIEWS: usize = 8;
const MAX_GROUPS: usize = 4096;

/// Caller assessment covering every contribution to every picture in the
/// range, including edge samples and effect support. Use the most restrictive
/// class present. Unassessed footage, shapes and marks must be Unknown.
pub struct Floor {
    pub frames: Range<u64>,
    pub class: Class,
    /// Loss assigned to having no movie. Use one fixed additive scale for
    /// all floors and forecasts throughout the request.
    pub missing_loss: u64,
    /// Hard limit for this shot independently of total loss.
    pub max_loss: u64,
}

/// Only settings actually consumed by the continuous software encoders.
/// H.264 uses RdPoint preset 0/1/2 for Speed/Balanced/Quality and qp_base 0
/// for VBR. HEVC and AV1 use preset 0 and the actual constant QP or qindex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    H264 { kbps: u32, preset: H264Preset },
    Hevc { qp: u8 },
    Av1 { qindex: u8 },
}

impl Setting {
    fn read(output: &OutputModule) -> Option<Self> {
        match output.format {
            // A runtime choice has no fixed RD point. The audited ladder
            // needs an explicit reference preset before it can price variants.
            OutputFormat::H264 if output.h264_preset != H264Preset::Auto => Some(Self::H264 { kbps: output.bitrate_kbps.max(100), preset: output.h264_preset }),
            OutputFormat::Hevc if output.codec.rate_control == RateControlMode::Quality => Some(Self::Hevc { qp: output.codec.hevc_qp() }),
            OutputFormat::Av1 if output.codec.rate_control == RateControlMode::Quality => Some(Self::Av1 { qindex: output.codec.av1_qindex() }),
            _ => None,
        }
    }

    fn codes(self) -> (u8, u8) {
        match self {
            Self::H264 { preset, .. } => {
                let code = match preset {
                    H264Preset::Speed => 0,
                    H264Preset::Balanced => 1,
                    H264Preset::Quality => 2,
                    H264Preset::Auto => u8::MAX,
                };
                (0, code)
            }
            Self::Hevc { qp } => (qp, 0),
            Self::Av1 { qindex } => (qindex, 0),
        }
    }
}

/// A fresh request for this exact job after all previous publications.
/// Return None if no current estimate exists. Prediction time consumes budget.
pub struct Request<'a, 'job> {
    pub index: usize,
    pub job: &'a Job<'job>,
    pub setting: Setting,
    pub published: &'a [Publication],
    pub remaining: Duration,
}

pub struct Forecast {
    pub setting: Setting,
    /// Sample the current model during this invocation. The validity window
    /// must extend through staging and admission to the renderer. Further
    /// upgrades also need an unexpired loss estimate for the current movie.
    pub issued: Instant,
    pub expires: Instant,
    /// One point per shot for this exact continuous pass, in output order.
    pub curves: Vec<ShotCurve>,
    /// Remaining render, probe, audio, drain, mux and publication cost.
    pub overhead: Duration,
    /// Positive allowance for uncertainty.
    pub margin: Duration,
}

pub struct Ranking<'a> {
    pub shots: &'a [Floor],
    pub groups: &'a [GopCap],
    /// Applies independently to each preview's video predictions.
    pub video: Budget,
    pub predict: &'a mut dyn FnMut(Request<'_, '_>) -> Option<Forecast>,
}

fn layout<'a>(job: &Job<'_>, shots: &[Floor], groups: &'a [GopCap]) -> Option<ShotLayout<'a>> {
    if shots.is_empty() || shots.len() > groups.len() || groups.len() > MAX_GROUPS || job.options.hardware.is_some() {
        return None;
    }
    let comp = job.project.comp(job.comp)?;
    // A whole-stream compression change can affect protected pictures even
    // outside the changed GOP. No independent region guarantee is available.
    if comp.layers.iter().any(|layer| {
        let mut expression = false;
        layer.props.walk("", &mut |_, property| expression |= property.has_expression());
        expression
            || matches!(layer.source, LayerSource::Text | LayerSource::Comp { .. })
            || layer.switches.motion_blur
            || layer.switches.frame_blend != FrameBlend::Off
            || layer.props.get("timeRemap").is_some()
            || layer.effects().is_some_and(|effects| !effects.children.is_empty())
    }) {
        return None;
    }
    let plan = ExportPlan::compile(job).ok()?;
    let interval = u64::from(job.output.keyint(plan.rate().as_f64()));
    let mut start = 0_u64;
    for group in groups {
        if group.end != start.saturating_add(interval).min(plan.frames()) {
            return None;
        }
        start = group.end;
    }
    let cuts: Vec<_> = shots.iter().skip(1).map(|shot| shot.frames.start).collect();
    let layout = ShotLayout::new(&plan, &cuts, groups).ok()?;
    for (floor, shot) in shots.iter().zip(layout.shots()) {
        if floor.frames != shot.frames || matches!(floor.class, Class::Unknown | Class::Text | Class::Face | Class::Logo) {
            return None;
        }
    }
    Some(layout)
}

// Permit only a compression change. In particular the full render settings
// include field order, cadence, depth, effects, proxy use and the sample clock.
fn variant(job: &Job<'_>, delivery: &Job<'_>) -> Option<Setting> {
    if job.settings != delivery.settings
        || job.nested_switches != delivery.nested_switches
        || !std::ptr::eq(job.footage, delivery.footage)
        || !same(job.expr, delivery.expr)
        || !same(job.accel, delivery.accel)
        || !same(job.options.renderer, delivery.options.renderer)
        || job.options.hardware.is_some()
    {
        return None;
    }
    let setting = Setting::read(job.output)?;
    if setting == Setting::read(delivery.output)? {
        return None;
    }
    let mut expected = delivery.output.clone();
    expected.output.clone_from(&job.output.output);
    expected.name.clone_from(&job.output.name);
    match setting {
        Setting::H264 { .. } => {
            expected.bitrate_kbps = job.output.bitrate_kbps;
            expected.h264_preset = job.output.h264_preset;
        }
        Setting::Hevc { .. } | Setting::Av1 { .. } => expected.codec.quality = job.output.codec.quality,
    }
    (&expected == job.output).then_some(setting)
}

fn same<T: ?Sized>(left: Option<&T>, right: Option<&T>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => std::ptr::eq(a, b),
        _ => false,
    }
}

struct Candidate<'a> {
    index: usize,
    setting: Setting,
    pass: Pass<'a>,
    destination: PathBuf,
}

struct Reference {
    losses: Vec<u64>,
    expires: Option<Instant>,
}

struct Score {
    slot: usize,
    gain: u64,
    nanos: u64,
    expires: Instant,
    losses: Vec<u64>,
}

impl Score {
    // Positive gain and time make a dominated pass lose automatically.
    // Exact products fit u128. Prefer earlier publication on an equal slope.
    fn beaten_by(&self, gain: u64, nanos: u64) -> bool {
        let left = u128::from(gain) * u128::from(self.nanos);
        let right = u128::from(self.gain) * u128::from(nanos);
        left > right || (left == right && nanos < self.nanos)
    }

    fn cost(&self) -> Duration {
        Duration::from_nanos(self.nanos)
    }
}

impl Ranking<'_> {
    fn score(&mut self, slot: usize, request: Request<'_, '_>, layout: &ShotLayout<'_>, current: &[u64], minimum: Duration) -> Option<Score> {
        let (point, losses, gain) = self.evaluate(request, layout, current, minimum)?;
        let gain = u64::try_from(gain).ok()?;
        let nanos = u64::try_from(point.cost.as_nanos()).ok()?;
        Some(Score { slot, gain, nanos, expires: point.expires, losses })
    }

    fn evaluate(&mut self, request: Request<'_, '_>, layout: &ShotLayout<'_>, current: &[u64], minimum: Duration) -> Option<(delivery::Point, Vec<u64>, u128)> {
        let slot = request.index;
        let setting = request.setting;
        let start = Instant::now();
        let forecast = (self.predict)(request)?;
        if forecast.setting != setting
            || forecast.issued < start
            || forecast.issued > Instant::now()
            || forecast.expires <= Instant::now()
            || forecast.overhead.is_zero()
            || forecast.margin.is_zero()
            || forecast.curves.len() != self.shots.len()
        {
            return None;
        }
        // Never let the allocator synthesize a cheaper, unrealizable hybrid.
        // Check every shot's floor before adding losses across the movie.
        let mut losses = Vec::with_capacity(current.len());
        let mut gain = 0_u128;
        for ((curve, floor), &previous) in forecast.curves.iter().zip(self.shots).zip(current) {
            let [point] = curve.alternatives.as_slice() else { return None };
            let loss = point.estimated_distortion;
            if (point.qp_base, point.preset) != setting.codes() || point.estimated_encode_us == 0 || loss > floor.max_loss {
                return None;
            }
            gain += u128::from(previous.checked_sub(loss)?);
            losses.push(loss);
        }
        if gain == 0 {
            return None;
        }
        let estimate = layout.estimate_fixed(&forecast.curves, self.video).ok()?;
        let cost = Duration::from_micros(estimate.encode_us).checked_add(forecast.overhead)?.checked_add(forecast.margin)?.max(minimum);
        let point = delivery::Point { slot, distortion: estimate.distortion, bits: estimate.bits, cost, expires: forecast.expires };
        Some((point, losses, gain))
    }
}

impl Run<'_> {
    fn choose(
        &self,
        candidates: &[Candidate<'_>],
        delivery: &Pass<'_>,
        ranking: &mut Ranking<'_>,
        layout: &ShotLayout<'_>,
        current: &Reference,
        published: &[Publication],
    ) -> Result<Score, Status> {
        let mut scores: Vec<Score> = Vec::new();
        let mut max_gain = None;
        for (slot, candidate) in candidates.iter().enumerate() {
            let remaining = self.remaining(&delivery.job)?;
            let pass = &candidate.pass;
            if current.expires.is_some_and(|limit| Instant::now() >= limit) {
                break;
            }
            if pass.estimate > remaining {
                continue;
            }
            // Two destinations can have different costs. Skip an alias only
            // when even zero loss at its admission floor cannot win. The
            // earlier score must survive all later callbacks and still fit
            // whenever the alias would. A representable gain is at most u64::MAX.
            if scores.iter().any(|score| {
                candidates[score.slot].setting == candidate.setting
                    && score.expires.saturating_duration_since(self.start) >= self.budget
                    && score.cost() <= pass.estimate
                    && !score.beaten_by(
                        *max_gain.get_or_insert_with(|| current.losses.iter().copied().fold(0_u64, u64::saturating_add)),
                        u64::try_from(pass.estimate.as_nanos()).unwrap_or(u64::MAX),
                    )
            }) {
                self.remaining(&pass.job)?; // A skipped prediction still observes the job's stop flag.
                continue;
            }
            let request = Request { index: candidate.index, job: &pass.job, setting: candidate.setting, published, remaining: self.remaining(&pass.job)? };
            if let Some(score) = ranking.score(slot, request, layout, &current.losses, pass.estimate) {
                scores.push(score);
            }
        }
        // The last prediction may have consumed an earlier candidate's slack.
        let remaining = self.remaining(&delivery.job)?;
        let now = Instant::now();
        scores
            .into_iter()
            .filter(|s| s.expires > now && current.expires.is_none_or(|limit| limit > now) && s.cost() <= remaining)
            .reduce(|a, b| if a.beaten_by(b.gain, b.nanos) { b } else { a })
            .ok_or(Status::NotAdmitted { estimate: delivery.estimate, remaining })
    }

    async fn ranked(
        &mut self,
        previews: Vec<Pass<'_>>,
        delivery: Pass<'_>,
        mut ranking: Ranking<'_>,
        audit: Option<Audit<'_>>,
        published: &mut Vec<Publication>,
    ) -> Result<(), Status> {
        let index = previews.len();
        self.remaining(&delivery.job)?;
        let target = preflight(&delivery, &delivery.job).map_err(|error| Status::Invalid { index, error })?;
        let remaining = self.remaining(&delivery.job)?;
        if delivery.estimate <= remaining {
            // No preview planning, callbacks or directory probes on this path.
            let receipt = self.export(index, delivery, &target, None, None, None).await?;
            return self.record(receipt, published, true);
        }

        // Remaining time only decreases. The caller's minimum cost of delivery
        // already exceeds it. Never relabel a cheaper pass as delivery.
        if previews.len() > MAX_PREVIEWS {
            return Err(Status::Invalid { index, error: invalid("too many deadline previews") });
        }
        let Some(layout) = layout(&delivery.job, ranking.shots, ranking.groups) else {
            return Err(Status::NotAdmitted { estimate: delivery.estimate, remaining: self.remaining(&delivery.job)? });
        };
        if let Some(policy) = audit
            && (policy.max_error.len() != ranking.shots.len() || crate::wants_audio(&delivery.job) || delivery.job.output.format != OutputFormat::H264)
        {
            return Err(Status::Invalid { index, error: invalid("audited previews require silent H.264 and one peak limit per shot") });
        }
        let mut current = Reference { losses: ranking.shots.iter().map(|floor| floor.missing_loss).collect(), expires: None };
        let mut names = std::collections::HashSet::from([target.to_string_lossy().to_lowercase()]);
        let mut candidates = Vec::new();
        for (index, pass) in previews.into_iter().enumerate() {
            if pass.estimate > self.remaining(&delivery.job)? {
                continue;
            }
            let Some(setting) = variant(&pass.job, &delivery.job) else { continue };
            if audit.is_some() && !Pictures::compatible(&pass.job, &delivery.job) {
                continue;
            }
            let destination = preflight(&pass, &delivery.job).map_err(|error| Status::Invalid { index, error })?;
            if !names.insert(destination.to_string_lossy().to_lowercase()) {
                return Err(Status::Invalid { index, error: invalid("each movie needs a different destination") });
            }
            candidates.push(Candidate { index, setting, pass, destination });
        }

        if candidates.is_empty() {
            return Err(Status::NotAdmitted { estimate: delivery.estimate, remaining: self.remaining(&delivery.job)? });
        }
        let pictures = if let Some(policy) = audit {
            let limit = candidates.iter().filter_map(|c| c.pass.job.options.cache_budget).fold(policy.cache_bytes, usize::min);
            let cache = Pictures::new(&delivery.job, limit, true).ok_or_else(|| Status::Failed(invalid("no bounded reference cache for audited previews")))?;
            Some(cache)
        } else {
            None
        };
        let mut history = History::default();
        loop {
            let score = self.choose(&candidates, &delivery, &mut ranking, &layout, &current, published)?;
            let Candidate { index, setting, mut pass, destination } = candidates.remove(score.slot);
            pass.estimate = score.cost();
            let expires = current.expires.map_or(score.expires, |limit| limit.min(score.expires));
            history.retain = candidates.iter().any(|other| other.setting != setting);
            let review = audit.map(|policy| Review {
                floors: ranking.shots,
                groups: ranking.groups,
                budget: ranking.video,
                limits: policy.max_error,
                previous: published.last().map(|p| p.observations.as_slice()),
                history: Some(&mut history),
            });
            let sharing = pictures.as_ref().map(super::Sharing::Across);
            let receipt = self.export(index, pass, &destination, Some(expires), sharing, review).await?;
            current = if audit.is_some() {
                // A completed decode replaces the prediction, including its expiry.
                Reference { losses: receipt.observations.iter().map(|o| o.loss).collect(), expires: None }
            } else {
                Reference { losses: score.losses, expires: Some(score.expires) }
            };
            self.record(receipt, published, false)?;
            // The same effective compressor under another name cannot improve
            // this movie, even if a later model would give it a different price.
            candidates.retain(|other| other.setting != setting);
        }
    }
}

/// Opt in to delivery-first scheduling with at most eight optional previews.
/// Supply positive all-in estimates valid for this request. They are admission
/// floors. Only when delivery cannot fit are previews considered. Unsupported
/// variants, missing classification or invalid forecasts cannot authorize a
/// preview. The normal ordered API remains available for other workflows.
///
/// Use distinct unused destinations as for [super::export_frontier_async].
/// Keep inputs, rendering providers, classifications and the loss scale fixed.
/// For each decision provide current predictions for the exact jobs requested.
/// A duplicate setting that cannot win even at zero loss may receive no
/// prediction request. Identify candidates by index, never by call count.
/// No estimate or class is inferred from a codec preset. The scheduler cannot
/// verify the caller's predictions or detect a falsely labelled background.
///
/// Published indices refer to the original vector. A preview-only run ends
/// with [Status::NotAdmitted] for delivery unless stopped or failed. Check
/// [Outcome::deadline_missed] separately even on I/O error or cancellation.
pub async fn export_ranked_async<'a>(
    previews: Vec<Pass<'a>>,
    delivery: Pass<'a>,
    ranking: Ranking<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    schedule(previews, delivery, ranking, None, budget, cancel, notify).await
}

/// Like [export_ranked_async], with full staged decode before each preview
/// publication. Direct delivery remains unchanged. Only silent generated CPU
/// H.264 previews that fit the reference cache qualify. Supply shot losses
/// and forecasts as total squared 8-bit Y, Cb and Cr sample errors. Include
/// decode time in forecast overhead. Any failed audit stops the request and
/// preserves earlier movies. Each upgrade must also preserve or reduce the
/// peak error in each plane at every display time. The explicit peak limits
/// require calibration.
///
/// When another distinct setting remains, spare reference memory can retain
/// up to 4 MiB of exact decoder inputs. An identical upgrade fails the same
/// strict improvement test before decoding. Any difference requires decoding
/// from the beginning, including every per-picture plane check and flush.
/// Continue to budget the entire audit for every forecast.
pub async fn export_audited_async<'a>(
    previews: Vec<Pass<'a>>,
    delivery: Pass<'a>,
    ranking: Ranking<'_>,
    audit: Audit<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    schedule(previews, delivery, ranking, Some(audit), budget, cancel, notify).await
}

async fn schedule<'a>(
    previews: Vec<Pass<'a>>,
    delivery: Pass<'a>,
    ranking: Ranking<'_>,
    audit: Option<Audit<'_>>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let delivery_index = previews.len();
    let mut published = Vec::new();
    let status = match run.ranked(previews, delivery, ranking, audit, &mut published).await {
        Ok(()) => Status::Delivered,
        Err(status) => status,
    };
    run.finish(status, delivery_index, published)
}

/// Result of explicitly allowing the software H.264 preset (and hence bytes
/// and picture reordering) to change. A selection is not proof of publication.
#[derive(Debug)]
#[must_use]
pub struct Tuned {
    pub selected: Option<H264Preset>,
    pub outcome: Outcome,
}

/// Choose one continuous delivery, preserving bitrate, timing and render
/// settings. Supply current per-shot forecasts for each supported preset
/// using the same squared-error scale and limits as [export_audited_async].
/// The pass estimate is a common lower bound, independent of preset. Include
/// staged decode in overhead. No candidate means no file. Slots 0, 1 and 2
/// identify Speed, Balanced and Quality throughout prediction and publication.
///
/// For eligible silent generated CPU movies only. The same strict path,
/// unchanged-input and cancellation requirements as [super::export_frontier_async]
/// apply. All forecasts consume the deadline. We minimize predicted distortion,
/// then video bits, then time. Actual shot and payload limits are checked before
/// publication. No observed comparison with unencoded alternatives is implied.
pub async fn export_autotuned_async(
    delivery: Pass<'_>,
    mut ranking: Ranking<'_>,
    audit: Audit<'_>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Tuned {
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let mut published = Vec::new();
    let mut selected = None;
    let mut index = 0;
    let result = async {
        run.remaining(&delivery.job)?;
        let destination = preflight(&delivery, &delivery.job).map_err(|error| Status::Invalid { index, error })?;
        let unsupported =
            || Status::Invalid { index: 0, error: invalid("preset tuning requires an auditable silent CPU H.264 movie and complete shot limits") };
        if delivery.job.output.format != OutputFormat::H264 || crate::wants_audio(&delivery.job) || audit.max_error.len() != ranking.shots.len() {
            return Err(unsupported());
        }
        let layout = layout(&delivery.job, ranking.shots, ranking.groups).ok_or_else(unsupported)?;
        let pictures = Pictures::new(&delivery.job, audit.cache_bytes, true).ok_or_else(unsupported)?;
        let original = Setting::read(delivery.job.output).ok_or_else(unsupported)?.codes().1;
        let outputs =
            [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality].map(|h264_preset| OutputModule { h264_preset, ..delivery.job.output.clone() });
        let current: Vec<_> = ranking.shots.iter().map(|s| s.missing_loss).collect();
        let mut job = Job { output: &outputs[0], ..delivery.job };
        let mut points = Vec::with_capacity(outputs.len());
        for (slot, output) in outputs.iter().enumerate() {
            job.output = output;
            let setting = Setting::read(output).ok_or_else(unsupported)?;
            let request = Request { index: slot, job: &job, setting, published: &[], remaining: run.remaining(&job)? };
            if let Some((point, _, _)) = ranking.evaluate(request, &layout, &current, delivery.estimate) {
                points.push(point);
            }
        }
        let remaining = run.remaining(&job)?;
        let pick = delivery::select(&points, Instant::now(), remaining, usize::from(original)).map_err(|cost| match cost {
            Some(estimate) => Status::NotAdmitted { estimate, remaining },
            None => Status::Failed(invalid("no current H.264 preset forecast satisfies the shot and video limits")),
        })?;
        index = pick.slot;
        job.output = &outputs[index];
        selected = Some(job.output.h264_preset);
        let review = Review { floors: ranking.shots, groups: ranking.groups, budget: ranking.video, limits: audit.max_error, previous: None, history: None };
        let pass = Pass { job, estimate: pick.cost };
        let sharing = Some(super::Sharing::Across(&pictures));
        let receipt = run.export(index, pass, &destination, Some(pick.expires), sharing, Some(review)).await?;
        run.record(receipt, &mut published, true)
    }
    .await;
    let status = result.err().unwrap_or(Status::Delivered);
    Tuned { selected, outcome: run.finish(status, index, published) }
}
