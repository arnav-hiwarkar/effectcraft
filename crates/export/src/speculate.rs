//! Native, explicit idle preparation of independent video groups.
//!
//! The host chooses the likely dirty group and supplies the generation of the
//! immutable job snapshot. Increment the shared counter on edits and reloads,
//! without recycling values. Call [Speculator::prepare] or [Speculator::prepare_ahead] on an idle worker,
//! then [Speculator::export] on click or [Speculator::discard] on invalidation.
//! With EFFECTCRAFT_PRERENDER=1 ordinary continuous exports also check
//! their own [JobOptions::idle] handoff. No process-wide ticket search.

mod idle;

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use effectcraft_render::disk_cache::DiskCache;

use crate::credits::{self, Pool, Stage};
use crate::encode::{VideoEncoder, output_codes};
use crate::hevc_av1::{Av1, Hevc};
use crate::kept::{Stream, StreamPlan};
use crate::render_queue::{AudioOutput, CodecProfile, OutputFormat, RateControlMode, RenderLog, RenderSettings, TimeSpan};
use crate::{Cx, ExportError, Job, JobOptions, Progress, Report, Result};

pub mod admission;

const SPOOL: u64 = 64 << 20;
const MOVIE: u64 = 16 << 20;
const MAX_GROUPS: usize = 16;
// Permit four seconds at 60 Hz when the unchanged total pixel budget
// admits it. Render batches, live writes and lifetime stay bounded separately.
const MAX_GROUP_FRAMES: u64 = 240;
const WINDOW_PIXELS: u64 = 8 << 20;
const MAX_AGE: Duration = Duration::from_secs(120);

pub use idle::Revision;

fn enabled() -> bool {
    std::env::var_os("EFFECTCRAFT_PRERENDER").is_some_and(|v| v == "1")
}

struct Opening {
    comp: crate::ItemId,
    settings: RenderSettings,
    output: crate::render_queue::OutputModule,
    ticket: Prepared,
}

/// Share one handoff between an idle worker and its intended foreground job.
/// Drop or invalidate on edits, reloads, or changes of output intent.
#[derive(Default)]
pub struct IdleExport(idle::Handoff<Opening>);

impl IdleExport {
    /// Call on a background tick with elapsed time since last activity.
    /// Predict the opening group only. The caller owns the immutable snapshot
    /// and advances the revision clock before exposing an edit.
    pub fn tick(&self, job: &Job<'_>, quiet: Duration, revision: Revision, mut sample: impl FnMut() -> Conditions) -> Result<bool> {
        self.0.prepare(
            enabled(),
            quiet,
            || revision.current(),
            |current| {
                let mut worker = Speculator::default();
                worker.prepare_ahead(job, 0, 1, revision.clone(), false, || if current() { sample() } else { Conditions::default() })?;
                Ok(worker.ready.map(|ticket| Opening { comp: job.comp, settings: job.settings.clone(), output: job.output.clone(), ticket }))
            },
        )
    }

    /// Also notify foreground preview demand, even if it ends between samples.
    pub fn invalidate(&self) {
        drop(self.0.take());
    }

    pub(crate) fn claim(&self, job: &Job<'_>) -> Option<Prepared> {
        if !enabled() {
            return None;
        }
        let opening = self.0.take()?;
        // Unlike explicit speculative joins, this prediction is for one
        // specific range. Never remap it onto a trim or a different comp.
        if opening.comp != job.comp || &opening.settings != job.settings || &opening.output != job.output {
            return None;
        }
        let ticket = opening.ticket;
        let comp = job.project.comp(job.comp)?;
        (ticket.first_frame == job.settings.first_frame(comp) && ticket.valid(job)).then_some(ticket)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Power {
    #[default]
    Unknown,
    Battery,
    External,
}

/// Live host readings. Spare capacity excludes the foreground reserve.
#[derive(Clone, Copy, Debug, Default)]
pub struct Conditions {
    pub idle: bool,
    pub power: Power,
    pub spare_memory: u64,
    pub spare_disk: u64,
}

impl Conditions {
    fn permits(self, allow_battery: bool) -> bool {
        self.idle && (self.power == Power::External || (allow_battery && self.power == Power::Battery))
    }
}

fn grants(allow_battery: bool, mut sample: impl FnMut() -> Conditions) -> impl FnMut(bool) -> bool {
    move |admit| {
        let state = sample();
        state.permits(allow_battery) && (!admit || (state.spare_memory >= 512 << 20 && state.spare_disk >= SPOOL)) && !crate::qos::foreground_active()
    }
}

// A longer group may spend more idle time, but it must not raise the
// number of pictures in memory between progress checks.
pub(crate) fn render_window((w, h): (u32, u32), total: u64, requested: u64) -> u64 {
    let pixels = u64::from(w) * u64::from(h);
    if pixels.saturating_mul(total) > WINDOW_PIXELS { 1 } else { requested }
}

struct Plan {
    groups: usize,
    pixels: u64,
    /// Start no further group that is unlikely to finish within this time.
    until: Duration,
}

impl Plan {
    const ONE: Self = Self { groups: 1, pixels: WINDOW_PIXELS, until: Duration::MAX };

    fn ahead(groups: usize) -> Self {
        Self { groups: groups.min(MAX_GROUPS), pixels: WINDOW_PIXELS * MAX_GROUPS as u64, until: Duration::MAX }
    }

    // No total pixel allowance: 128 Mi pixels end after one two-second HD
    // group and before any UHD group. Work stays bounded by group count and
    // length, spool space and per-frame preemption. Expiry retires the whole
    // ticket, so stop early enough to leave half its life for the click.
    fn whole(groups: usize) -> Self {
        Self { groups: groups.min(MAX_GROUPS), pixels: u64::MAX, until: MAX_AGE / 2 }
    }

    fn admits_another(&self, elapsed: Duration, slowest: Duration) -> bool {
        elapsed.saturating_add(slowest) <= self.until
    }

    // The horizon bounds work across all groups. A partial final group
    // is eligible only if it is also the movie's real final tail.
    fn horizon(&self, (w, h): (u32, u32), start: u64, total: u64) -> u64 {
        let pixels = u64::from(w) * u64::from(h);
        total.min(start.saturating_add(self.pixels / pixels.max(1)))
    }
}

/// Forecast for one idle request. Estimates are advisory and grant no reuse rights.
#[derive(Clone, Copy, Debug)]
pub struct IdleForecast {
    pub hit_per_mille: u16,
    pub saved_ms_on_hit: u64,
    pub wasted_ms_on_miss: u64,
}

impl IdleForecast {
    /// Expected net benefit in microseconds. Missing costs or invalid probability fail closed.
    pub fn score_us(self) -> Option<i128> {
        let hit = i128::from(self.hit_per_mille);
        if hit > 1000 || self.saved_ms_on_hit == 0 || self.wasted_ms_on_miss == 0 {
            return None;
        }
        Some(hit * i128::from(self.saved_ms_on_hit) - (1000 - hit) * i128::from(self.wasted_ms_on_miss))
    }
}

/// Work including unsuccessful attempts. Times are wall durations
/// on the idle worker. Progress counts exclude any work the codec never reported.
#[derive(Clone, Copy, Debug, Default)]
pub struct Receipt {
    /// Distinct groups sealed for handoff. A repeated action counts once.
    pub prepared: u64,
    /// Forecast refusals before sampling idle conditions or replacing a ticket.
    pub score_refusals: u64,
    /// Sealed predictions explicitly discarded or replaced before export.
    pub abandoned_tickets: u64,
    pub abandoned_groups: u64,
    pub interrupted: u64,
    pub hits: u64,
    pub misses: u64,
    pub replayed_frames: u64,
    pub idle: Duration,
    pub wasted: Duration,
    pub wasted_frames: u64,
    /// Distinct captures on the last settled ticket, excluding unfinished work.
    pub last_sealed_frames: u64,
    /// Subset of `last_sealed_frames` unused by a successful publication.
    pub last_unused_frames: u64,
    /// Packet payload in the same distinct captures, excluding cache metadata.
    pub last_sealed_bytes: u64,
    /// Subset of `last_sealed_bytes` unused by a successful publication.
    pub last_unused_bytes: u64,
    /// Multi-group requests reduced to one before ordinary eligibility checks.
    pub limited_lookaheads: u64,
}

struct Group {
    frames: Range<u64>,
    action: u128,
    payload_bytes: u64,
    cost: Duration,
    used: AtomicBool,
}

/// A cancelled writer can have enqueued a complete cache entry before
/// reporting cancellation. Only expose actions verified after writer drain.
#[derive(Clone)]
pub(crate) struct Session {
    revision: Revision,
    groups: Arc<[Group]>,
}

impl Session {
    pub(crate) fn current(&self) -> bool {
        self.revision.current()
    }

    pub(crate) fn actions(&self) -> impl Iterator<Item = u128> + '_ {
        self.groups.iter().map(|g| g.action)
    }

    pub(crate) fn replay(&self, action: u128) {
        if let Some(group) = self.groups.iter().find(|g| g.action == action) {
            group.used.store(true, Ordering::Relaxed);
        }
    }
}

// One slot through writer drain, ticket retention and foreground consumption.
// Identify the private cache by allocation, never by a path or a job label.
// No lock survives a disk operation, callback or export.
static SLOT: Mutex<Option<(Weak<DiskCache>, Session)>> = Mutex::new(None);

pub(crate) fn session(cache: &DiskCache) -> Option<Session> {
    let slot = SLOT.lock().unwrap_or_else(PoisonError::into_inner);
    let (owner, session) = slot.as_ref()?;
    std::ptr::eq(owner.as_ptr(), cache).then(|| session.clone())
}

struct Permit;

impl Drop for Permit {
    fn drop(&mut self) {
        *SLOT.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

struct Spool {
    cache: Arc<DiskCache>,
    _dir: tempfile::TempDir,
    _permit: Permit,
}

impl Spool {
    fn open(revision: &Revision) -> Result<Option<Self>> {
        let session = Session { revision: revision.clone(), groups: Arc::default() };
        {
            let mut slot = SLOT.lock().unwrap_or_else(PoisonError::into_inner);
            if slot.is_some() {
                return Ok(None);
            }
            *slot = Some((Weak::new(), session.clone()));
        }
        let permit = Permit;
        let dir = tempfile::tempdir().map_err(crate::io)?;
        let cache = DiskCache::open(dir.path(), SPOOL).map_err(crate::io)?;
        *SLOT.lock().unwrap_or_else(PoisonError::into_inner) = Some((Arc::downgrade(&cache), session));
        Ok(Some(Self { cache, _dir: dir, _permit: permit }))
    }

    fn write(
        &self,
        job: &Job<'_>,
        frames: &Range<u64>,
        key: u128,
        pool: &'static Pool,
        permitted: &mut dyn FnMut(bool) -> bool,
        done: &mut u64,
    ) -> Result<Option<u64>> {
        // Leave room for a full new movie and its entry envelope.
        let stats = self.cache.stats();
        if stats.limit_bytes.saturating_sub(stats.bytes) < MOVIE + (1 << 20) {
            return Ok(None);
        }
        // Extra private strict sink, separate from the ordinary render
        // window. A refusal ends lookahead without a one-frame exception.
        let ceiling = effectcraft_render::memory::Accountant::global().budget();
        let Some(_sink) = pool.acquire(&[(Stage::Write, MOVIE as usize)], ceiling) else { return Ok(None) };
        let result = capture(job, self, frames, key, permitted, done);
        self.cache.flush();
        if self.cache.stats().failed != 0 {
            return Err(crate::io("could not write the idle export cache"));
        }
        if !result? || !permitted(false) {
            return Ok(None);
        }
        // A queued write can be refused. Verify the sealed entry, packet
        // count and first sync sample before admitting this action.
        let count = (frames.end - frames.start) as usize;
        let verified = self.cache.get_encoded_with_limits(key, SPOOL, count, MOVIE as usize);
        Ok(verified.filter(|u| u.packets.first().is_some_and(|p| p.key)).map(|u| u.len() as u64))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        // Also covers cancellation, an encoder error and unwinding.
        self.cache.flush();
    }
}

pub(crate) struct Prepared {
    first_frame: i64,
    format: OutputFormat,
    profile: CodecProfile,
    spool: Spool,
    session: Session,
    started: Instant,
}

impl Prepared {
    pub(crate) fn cache(&self) -> &DiskCache {
        &self.spool.cache
    }

    pub(crate) fn current(&self) -> bool {
        self.session.current()
    }

    fn valid(&self, job: &Job<'_>) -> bool {
        if !self.session.current() || self.started.elapsed() > MAX_AGE {
            return false;
        }
        let Some(comp) = job.project.comp(job.comp) else { return false };
        let origin = job.settings.first_frame(comp);
        let total = job.settings.frame_count(comp);
        // Prefer a complete group at its original time. Repeated shots
        // have only one spool record, so a trim can remove every recorded
        // position while retaining another occurrence. In that case probe
        // the new opening group. Pay for at most one ordered action walk.
        let candidate = self.session.groups.iter().find_map(|group| {
            let absolute = self.first_frame.checked_add(i64::try_from(group.frames.start).ok()?)?;
            let start = u64::try_from(absolute.checked_sub(origin)?).ok()?;
            let end = start.checked_add(group.frames.end - group.frames.start)?;
            (end <= total && self.spool.cache.encoded_bytes(group.action).is_some()).then_some(start..end)
        });
        let frames = candidate.filter(|range| eligible(job, range.start).as_ref() == Some(range)).or_else(|| eligible(job, 0));
        let Some(frames) = frames else { return false };
        let width = frames.end - frames.start;
        let matches_width = |g: &Group| g.frames.end - g.frames.start == width;
        if !self.session.groups.iter().any(matches_width) {
            return false;
        }
        // A position or matching length never authorizes delivery. Require
        // a sealed action admitted after writer drain. The foreground reader
        // independently verifies the action, packets and live sources.
        let Ok(Some(key)) = action(job, &self.spool.cache, frames) else { return false };
        self.session.groups.iter().any(|g| matches_width(g) && g.action == key)
            && self.spool.cache.holds_encoded(key)
            && self.started.elapsed() <= MAX_AGE
            && self.session.current()
    }

    fn settle(&self, receipt: &mut Receipt, published: bool) {
        // A repeated action can replay many times. Score each sealed capture
        // once, and only credit it after successful publication.
        receipt.last_sealed_frames = 0;
        receipt.last_unused_frames = 0;
        receipt.last_sealed_bytes = 0;
        receipt.last_unused_bytes = 0;
        for group in self.session.groups.iter() {
            let frames = group.frames.end - group.frames.start;
            receipt.last_sealed_frames += frames;
            receipt.last_sealed_bytes += group.payload_bytes;
            if !published || !group.used.load(Ordering::Relaxed) {
                receipt.wasted += group.cost;
                receipt.wasted_frames += frames;
                receipt.last_unused_frames += frames;
                receipt.last_unused_bytes += group.payload_bytes;
            }
        }
    }
}

#[derive(Default)]
pub struct Speculator {
    ready: Option<Prepared>,
    next_forecast: Option<IdleForecast>,
    receipt: Receipt,
    waste_guard: bool,
    payload_guard: bool,
    whole_groups: bool,
}

impl Speculator {
    /// Opt in for the next prepare or prepare_ahead call only. A nonpositive
    /// or invalid score returns false and preserves any existing prediction.
    pub fn score_next(&mut self, forecast: IdleForecast) {
        self.next_forecast = Some(forecast);
    }

    /// Opt in per worker. After more than 30% unused sealed frames, try
    /// only the first group until another ticket settles. Off by default.
    pub fn set_waste_guard(&mut self, enabled: bool) {
        self.waste_guard = enabled;
    }

    /// Independently limit lookahead after more than 20% unused sealed
    /// packet bytes on the last settled ticket. Off by default.
    pub fn set_payload_guard(&mut self, enabled: bool) {
        self.payload_guard = enabled;
    }

    /// Let prepare_ahead continue past its total pixel allowance, so UHD
    /// groups and more than one HD group can be sealed. Every other limit
    /// and the exact replay checks are unchanged. Off by default.
    pub fn set_whole_groups(&mut self, enabled: bool) {
        self.whole_groups = enabled;
    }

    pub fn receipt(&self) -> Receipt {
        self.receipt
    }

    /// Charge an unused prediction, including replacement by a newer guess.
    pub fn discard(&mut self) {
        if let Some(old) = self.ready.take() {
            self.receipt.abandoned_tickets += 1;
            self.receipt.abandoned_groups += old.session.groups.len() as u64;
            old.settle(&mut self.receipt, false);
        }
    }

    /// Try one aligned group beginning at output frame `start`.
    pub fn prepare(&mut self, job: &Job<'_>, start: u64, revision: Revision, allow_battery: bool, sample: impl FnMut() -> Conditions) -> Result<bool> {
        self.try_prepare(job, start, Plan::ONE, revision, &credits::SHARED, grants(allow_battery, sample))
    }

    /// Opt in with EFFECTCRAFT_CUT_CACHE=1 and automatic keyframes (two
    /// seconds). Supply a half-open edit in output frames and the maximum
    /// temporal dependency on either side, also in frames. On moved cuts
    /// include both old and new extents. Advance the revision on every edit
    /// as usual: this hint only selects work, never authorizes reuse.
    ///
    /// Like prepare_ahead, may seal only a bounded prefix of the request.
    pub fn prepare_dirty(
        &mut self,
        job: &Job<'_>,
        dirty: Range<u64>,
        radius: u64,
        revision: Revision,
        allow_battery: bool,
        sample: impl FnMut() -> Conditions,
    ) -> Result<bool> {
        if job.output.keyframe_interval != 0 || !revision.current() {
            return Ok(false);
        }
        let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
        let total = job.settings.frame_count(comp);
        let Some(cuts) = crate::kept::anchors::Anchors::partition(job, comp, total) else { return Ok(false) };
        let interval = u64::from(job.output.keyint(job.settings.rate(comp).as_f64()));
        let Some(span) = cuts.dirty_span(dirty, radius, interval) else { return Ok(false) };
        // Count only the bounded prefix the worker can visit. A short shot
        // still consumes one group, even when several fit in two seconds.
        let groups = std::iter::successors(Some(span.start), |&start| cuts.end(start, interval)).take_while(|&start| start < span.end).take(MAX_GROUPS).count();
        self.prepare_ahead(job, span.start, groups, revision, allow_battery, sample)
    }

    /// Visit at most `groups` consecutive aligned groups (capped at 16).
    /// The total allowance is 128 Mi pixels across all visits unless
    /// [Self::set_whole_groups] is enabled. Groups
    /// larger than the single-call allowance use one-frame render batches.
    /// Returns true if any verified work is ready, even if the next group
    /// was preempted. A revision change, stop or error retires the whole
    /// prediction. Every admitted call replaces the previous prediction.
    pub fn prepare_ahead(
        &mut self,
        job: &Job<'_>,
        start: u64,
        groups: usize,
        revision: Revision,
        allow_battery: bool,
        sample: impl FnMut() -> Conditions,
    ) -> Result<bool> {
        let plan = if self.whole_groups { Plan::whole(groups) } else { Plan::ahead(groups) };
        self.try_prepare(job, start, plan, revision, &credits::SHARED, grants(allow_battery, sample))
    }

    fn admit(&mut self, mut plan: Plan) -> Plan {
        self.discard();
        // Score after replacement so the abandoned ticket counts. Keep the
        // ahead pixel budget: Plan::ONE could exclude the first HD group.
        let frames = self.waste_guard && self.receipt.last_unused_frames * 10 > self.receipt.last_sealed_frames * 3;
        let payload = self.payload_guard && self.receipt.last_unused_bytes > self.receipt.last_sealed_bytes / 5;
        if plan.groups > 1 && (frames || payload) {
            plan.groups = 1;
            self.receipt.limited_lookaheads += 1;
        }
        plan
    }

    fn try_prepare(
        &mut self,
        job: &Job<'_>,
        start: u64,
        plan: Plan,
        revision: Revision,
        pool: &'static Pool,
        mut granted: impl FnMut(bool) -> bool,
    ) -> Result<bool> {
        if let Some(forecast) = self.next_forecast.take()
            && forecast.score_us().is_none_or(|score| score <= 0)
        {
            self.receipt.score_refusals += 1;
            return Ok(false);
        }
        let plan = self.admit(plan);
        let started = Instant::now();
        let current = || !job.options.stop.is_some_and(|stop| stop.load(Ordering::Acquire)) && revision.current() && started.elapsed() <= MAX_AGE;
        let mut interrupted = false;
        let mut permitted = |admit: bool| {
            let ok = granted(admit) && current();
            interrupted |= !ok;
            ok
        };
        let mut batch = Batch::default();
        let result = batch.run(job, start, plan, &revision, pool, &mut permitted);
        let cost = started.elapsed();
        self.receipt.idle += cost;
        self.receipt.interrupted += u64::from(interrupted);
        // Include refused work and incomplete groups in waste immediately.
        // Completed groups are settled separately at publication or discard.
        if current()
            && !batch.groups.is_empty()
            && let Ok(Some(spool)) = result
        {
            let first_frame = job.settings.first_frame(job.project.comp(job.comp).ok_or(ExportError::NoComp)?);
            self.receipt.prepared += batch.groups.len() as u64;
            self.receipt.wasted += cost.saturating_sub(batch.groups.iter().map(|g| g.cost).sum());
            self.receipt.wasted_frames += batch.pending;
            let session = Session { revision, groups: batch.groups.into() };
            *SLOT.lock().unwrap_or_else(PoisonError::into_inner) = Some((Arc::downgrade(&spool.cache), session.clone()));
            self.ready = Some(Prepared { first_frame, format: job.output.format, profile: job.output.codec.profile, spool, session, started });
            return Ok(true);
        }
        self.receipt.wasted += cost;
        self.receipt.wasted_frames += batch.pending + batch.groups.iter().map(|g| g.frames.end - g.frames.start).sum::<u64>();
        result.map(|_| false)
    }

    /// Consume the ticket once. A miss runs the original job unchanged.
    /// Count a hit only after successful publication and actual packet replay.
    pub fn export(&mut self, job: Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        // Both fields are part of every action. Release an incompatible
        // spool before constructing a probe encoder or starting fresh work.
        if let Some(ticket) = &self.ready
            && (ticket.format != job.output.format || ticket.profile != job.output.codec.profile)
        {
            self.discard();
        }
        let Some(ticket) = self.ready.take() else {
            self.receipt.misses += 1;
            return crate::export(&job, progress);
        };
        let _foreground = crate::qos::foreground();
        let valid = ticket.valid(&job);
        let result = if valid {
            let reader = Job { options: JobOptions { kept: Some(&ticket.spool.cache), ..job.options }, ..job };
            crate::export(&reader, &mut |p| ticket.session.current() && progress(p) && ticket.session.current())
        } else {
            crate::export(&job, progress)
        };
        let replayed = if valid { result.as_ref().map_or(0, |r| r.timing.reused_frames) } else { 0 };
        ticket.settle(&mut self.receipt, replayed > 0);
        if replayed > 0 {
            self.receipt.hits += 1;
            self.receipt.replayed_frames += replayed;
        } else {
            self.receipt.misses += 1;
        }
        result
    }
}

#[derive(Default)]
struct Batch {
    groups: Vec<Group>,
    pending: u64,
}

impl Batch {
    fn run(
        &mut self,
        job: &Job<'_>,
        mut start: u64,
        plan: Plan,
        revision: &Revision,
        pool: &'static Pool,
        permitted: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Option<Spool>> {
        let opened = Instant::now();
        let mut began = opened;
        if plan.groups == 0 || !permitted(true) {
            return Ok(None);
        }
        let Some(first) = eligible(job, start) else { return Ok(None) };
        let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
        let total = job.settings.frame_count(comp);
        let horizon = plan.horizon(job.settings.output_size(comp), start, total);
        if first.end > horizon {
            return Ok(None);
        }
        let Some(spool) = Spool::open(revision)? else { return Ok(None) };
        {
            // A probe clones the project and constructs a codec description.
            // Share only that immutable description across this prediction.
            // Each action still walks the ordered frame keys before and after.
            let probe = private(job, &spool.cache, job.settings, job.output);
            let cx = Cx::new(&probe);
            let Some(stream) = descriptor(&cx)? else { return Ok(None) };
            for i in 0..plan.groups {
                // The next shot can be longer than the first. Recheck both
                // work limits before each write against the writer's partition.
                let Some(width) = stream.capture_frames(start) else { break };
                if width > MAX_GROUP_FRAMES || start + width > horizon {
                    break;
                }
                if i != 0 {
                    let slowest = self.groups.iter().map(|g| g.cost).max().unwrap_or_default();
                    if !plan.admits_another(opened.elapsed(), slowest) || !permitted(true) {
                        break;
                    }
                    began = Instant::now();
                }
                let frames = start..start + width;
                let Some(key) = stream.independent_action(frames.clone()) else { break };
                start = frames.end;
                if self.groups.iter().any(|g| g.action == key) {
                    continue;
                }
                let Some(payload_bytes) = spool.write(job, &frames, key, pool, permitted, &mut self.pending)? else { break };
                if stream.independent_action(frames.clone()) != Some(key) || !permitted(false) {
                    break;
                }
                self.groups.push(Group { frames, action: key, payload_bytes, cost: began.elapsed(), used: AtomicBool::new(false) });
                self.pending = 0;
            }
        }
        Ok(Some(spool))
    }
}

// Keep the host's normal disk cache, external encoders and shared compositor
// decisions out of this path. No unbounded padding or deep source downsize.
fn eligible(job: &Job<'_>, start: u64) -> Option<Range<u64>> {
    if !matches!(job.output.format, OutputFormat::Hevc | OutputFormat::Av1)
        || job.output.codec.rate_control != RateControlMode::Quality
        || !job.options.strict_footage
        || job.options.kept.is_some()
        || job.options.hardware.is_some()
        || job.options.staged_timeline
        || job.options.log == RenderLog::PlusPerFrameInfo
        || job.accel.is_some()
        || job.sink.is_some()
        || job.output.crop.enabled
        || job.output.resize.enabled
    {
        return None;
    }
    let comp = job.project.comp(job.comp)?;
    let interval = u64::from(job.output.keyint(job.settings.rate(comp).as_f64()));
    let total = job.settings.frame_count(comp);
    if interval == 0 || start >= total || total > 1 << 20 {
        return None;
    }
    let end = match crate::kept::anchors::Anchors::new(job, comp, total) {
        Some(cuts) => cuts.end(start, interval)?,
        None if start.is_multiple_of(interval) => start.saturating_add(interval).min(total),
        None => return None,
    };
    let (w, h) = job.settings.output_size(comp);
    if end - start > MAX_GROUP_FRAMES || u64::from(w) * u64::from(h) > WINDOW_PIXELS {
        return None;
    }
    effect_free(job.project, job.comp).then_some(start..end)
}

// LUT dependencies may appear only in the frame-key walk. Follow all
// reachable compositions, including layers outside the predicted span.
// Effects on a disconnected timeline cannot contribute to this export.
fn effect_free(project: &crate::Project, root: crate::ItemId) -> bool {
    let mut seen = std::collections::HashSet::from([root]);
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(comp) = project.comp(id) else { return false };
        for layer in &comp.layers {
            if layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)) {
                return false;
            }
            if let effectcraft_project::LayerSource::Comp { item } = layer.source
                && seen.insert(item)
            {
                pending.push(item);
            }
        }
    }
    true
}

fn private<'a>(job: &Job<'a>, cache: &'a DiskCache, settings: &'a RenderSettings, output: &'a crate::render_queue::OutputModule) -> Job<'a> {
    Job {
        project: job.project,
        footage: job.footage,
        expr: job.expr,
        accel: None,
        comp: job.comp,
        settings,
        output,
        path: "idle.mp4",
        sink: Some(&|_, _| {}),
        nested_switches: job.nested_switches,
        options: JobOptions {
            strict_footage: true,
            stop: job.options.stop,
            kept: Some(cache),
            strict_sink_budget: Some(MOVIE),
            cache_budget: Some(16 << 20),
            free_memory: job.options.free_memory,
            ..Default::default()
        },
    }
}

fn action(job: &Job<'_>, cache: &DiskCache, frames: Range<u64>) -> Result<Option<u128>> {
    let probe = private(job, cache, job.settings, job.output);
    let cx = Cx::new(&probe);
    Ok(descriptor(&cx)?.and_then(|s| s.independent_action(frames)))
}

fn descriptor<'c, 'a>(cx: &'c Cx<'a>) -> Result<Option<Stream<'c, 'a>>> {
    let comp = cx.comp().ok_or(ExportError::NoComp)?;
    let rate = cx.settings.rate(comp);
    let total = cx.settings.frame_count(comp);
    let (w, h) = crate::output_size(comp, cx.settings, cx.output);
    let codes = output_codes(&cx.project.settings, cx.output.channels);
    let entry = match cx.output.format {
        OutputFormat::Hevc => Hevc::new(w, h, rate, cx.output, codes, total, cx.options.stop)?.sample_entry(),
        OutputFormat::Av1 => Av1::new(w, h, rate, cx.output, codes)?.sample_entry(),
        _ => return Ok(None),
    };
    let plan = StreamPlan::mp4(cx.output, cx.output.keyint(rate.as_f64()), total);
    Ok(Stream::new(cx, comp, plan, || format!("{entry:?}")))
}

fn capture(job: &Job<'_>, spool: &Spool, frames: &Range<u64>, key: u128, permitted: &mut dyn FnMut(bool) -> bool, done: &mut u64) -> Result<bool> {
    let start = frames.start;
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let mut settings = job.settings.clone();
    let count = frames.end - start;
    let (origin, offset) = settings.pulldown_origin.unwrap_or((settings.span(comp).0, 0));
    settings.pulldown_origin = Some((origin, offset.saturating_add(start)));
    settings.time_span = TimeSpan::Custom { start: job.settings.frame_time(comp, start), end: job.settings.frame_time(comp, frames.end) };
    if settings.frame_count(comp) != count || (0..count).any(|i| settings.sample(comp, i) != job.settings.sample(comp, start + i)) {
        return Ok(false);
    }

    let mut output = job.output.clone();
    output.audio = AudioOutput::Off;
    let writer = private(job, &spool.cache, &settings, &output);
    let cx = Cx::new(&writer);
    if !permitted(false) || descriptor(&cx)?.and_then(|s| s.independent_action(0..count)) != Some(key) {
        return Ok(false);
    }
    let mut preempted = false;
    let mut progress = |p: &Progress| {
        *done = p.done;
        preempted = !permitted(false);
        !preempted
    };
    // Bypass public foreground registration. The strict sink's pending
    // movie dies with this Cx. Never publish or log a speculative file.
    let result = effectcraft_render::passes::block_on(crate::export_with(&cx, &mut progress, web_time::Instant::now(), Default::default()));
    if preempted && matches!(result, Err(ExportError::Cancelled)) {
        return Ok(false);
    }
    result?;
    crate::check_vector_draw(&cx.vector_failure)?;
    Ok(cx.sound())
}

/// Diagnostic only. No outcome permits packet reuse or skips an export.
#[cfg(feature = "sealed-track")]
#[derive(Debug, PartialEq, Eq)]
pub enum AvcShadow {
    Interrupted,
    UnverifiedProvider,
    IdentityMiss(crate::TrackMismatch),
    Matched { frames: u64 },
}

/// Audit a prior sealed track against two independent fresh captures of the
/// current revision. Only the comparison runs idle. The host funds and retains
/// all three captures. No spool, ticket or output is produced.
#[cfg(feature = "sealed-track")]
pub fn audit_avc(
    donor: &crate::SealedAvcTrack,
    fresh: &crate::SealedAvcTrack,
    control: &crate::SealedAvcTrack,
    revision: &Revision,
    sample: impl FnMut() -> Conditions,
) -> std::result::Result<AvcShadow, AvcShadowFailure> {
    let mut granted = grants(false, sample);
    donor.audit(fresh, control, || granted(true) && revision.current())
}

/// A failed control or a false identity hit invalidates the trial.
#[cfg(feature = "sealed-track")]
#[derive(Debug, PartialEq, Eq)]
pub enum AvcShadowFailure {
    RepeatedCapture,
    Control(crate::TrackMismatch),
    FalseHit(crate::TrackMismatch),
}

#[cfg(test)]
mod tests;
