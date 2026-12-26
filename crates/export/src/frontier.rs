//! Cooperative deadline export for native, separately named whole movies.
//! Only a successful publication advances the frontier. A frame count never does.
#![cfg(not(target_arch = "wasm32"))]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{Channels, Comp, ExportError, Job, Progress, RenderLog, Report, io, wants_audio};

mod adaptive;
mod audit;
mod cycle;
mod held;
mod pictures;
pub mod ranked;

pub use adaptive::{ProxyLadder, export_adaptive_async, export_proxy_async};
pub use audit::{Audit, Observation};
pub(crate) use cycle::Cycle;
pub use held::{HeldPreview, export_held_async};
pub(crate) use pictures::Pictures;

/// A caller-selected complete export with a positive estimate including finalization.
/// Estimates decide admission only. They never change the render or codec settings.
pub struct Pass<'a> {
    pub job: Job<'a>,
    pub estimate: Duration,
}

/// One-shot cancellation shared across all passes. A concurrent cancel waits for
/// any publication already committing. No publication can start after it returns.
#[derive(Default)]
pub struct Cancellation {
    stopped: AtomicBool,
    commit: Mutex<()>,
}

impl Cancellation {
    pub fn cancel(&self) {
        let _gate = self.commit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.stopped.store(true, Ordering::Release);
    }
}

#[derive(Debug)]
pub struct Publication {
    /// Zero-based, in caller order. The delivery index is the number of previews.
    pub index: usize,
    pub report: Report,
    /// Exact encoder inputs borrowed from a previous pass in this request.
    /// Separate from disk packet hits and in-movie replay.
    pub shared_frames: u64,
    /// Encoder submissions supplied by recurring poses within this movie.
    pub cycle_frames: u64,
    /// Only audited previews carry measured data, in shot order.
    pub observations: Vec<Observation>,
    /// Elapsed since the entire request began, sampled after publication.
    pub elapsed: Duration,
}

/// Return false to stop. A published movie remains committed even if its
/// notification requests a stop. There is no more work after delivery.
pub enum Event<'a> {
    Progress { index: usize, progress: &'a Progress },
    Published(&'a Publication),
}

#[derive(Debug)]
pub enum Status {
    /// The requested delivery was published within budget.
    Delivered,
    /// No pass ran. The index identifies the offending input.
    Invalid {
        index: usize,
        error: ExportError,
    },
    /// The next complete pass did not fit the remaining budget.
    NotAdmitted {
        estimate: Duration,
        remaining: Duration,
    },
    Cancelled,
    /// Includes a publication that began in time but returned late.
    Deadline,
    /// Export, validation or no-replace publication failed.
    Failed(ExportError),
}

#[derive(Debug)]
#[must_use]
pub struct Outcome {
    pub status: Status,
    pub delivery_index: usize,
    /// Successful publications in order, including any late commit.
    pub published: Vec<Publication>,
    pub elapsed: Duration,
    /// The deadline passed without a timely delivery, including during a
    /// failed operation. The original error or cancellation stays in status.
    pub deadline_missed: bool,
}

impl Outcome {
    /// Last complete movie, including on cancellation or failure. Only
    /// `Status::Delivered` fulfills the requested delivery within budget.
    pub fn frontier(&self) -> Option<&Publication> {
        self.published.last()
    }

    /// Last movie known to be published strictly before an elapsed-time
    /// cutoff. Pass the original budget to exclude a link that returned late,
    /// even if the run stopped on a different error.
    pub fn available_before(&self, cutoff: Duration) -> Option<&Publication> {
        self.published.iter().rev().find(|movie| movie.elapsed < cutoff)
    }

    pub fn delivery_fulfilled(&self) -> bool {
        matches!(self.status, Status::Delivered)
    }
}

struct Run<'a> {
    start: Instant,
    budget: Duration,
    cancel: &'a Cancellation,
    notify: &'a mut dyn FnMut(Event<'_>) -> bool,
}

#[derive(Clone, Copy)]
enum Sharing<'a> {
    WithinMovie,
    Across(&'a Arc<Pictures>),
}

impl Run<'_> {
    fn finish(&self, status: Status, delivery_index: usize, published: Vec<Publication>) -> Outcome {
        let elapsed = self.start.elapsed();
        let deadline_missed = elapsed >= self.budget && !matches!(status, Status::Delivered);
        Outcome { status, delivery_index, published, elapsed, deadline_missed }
    }

    fn remaining(&self, job: &Job<'_>) -> Result<Duration, Status> {
        if self.cancel.stopped.load(Ordering::Acquire) || job.options.stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return Err(Status::Cancelled);
        }
        let left = self.budget.saturating_sub(self.start.elapsed());
        if left.is_zero() { Err(Status::Deadline) } else { Ok(left) }
    }

    fn progress(&mut self, job: &Job<'_>, index: usize, progress: &Progress) -> Result<(), Status> {
        self.remaining(job)?;
        if !(self.notify)(Event::Progress { index, progress }) {
            return Err(Status::Cancelled);
        }
        self.remaining(job)?;
        Ok(())
    }

    fn admit(&self, job: &Job<'_>, estimate: Duration, expires: Option<Instant>) -> Result<(), Status> {
        let remaining = self.remaining(job)?;
        if estimate > remaining {
            return Err(Status::NotAdmitted { estimate, remaining });
        }
        if expires.is_some_and(|limit| Instant::now() >= limit) {
            return Err(Status::Failed(invalid("movie forecast expired before admission")));
        }
        Ok(())
    }

    async fn export(
        &mut self,
        index: usize,
        pass: Pass<'_>,
        destination: &Path,
        expires: Option<Instant>,
        sharing: Option<Sharing<'_>>,
        review: Option<audit::Review<'_>>,
    ) -> Result<Publication, Status> {
        self.admit(&pass.job, pass.estimate, expires)?;
        let stage = Stage::new(destination).map_err(Status::Failed)?;
        let requested = pass.job.path;
        let cancel = self.cancel;
        let stop = pass.job.options.stop.or(Some(&cancel.stopped));
        let job = Job { path: &stage.movie, options: crate::JobOptions { stop, ..pass.job.options }, ..pass.job };
        // Opening the staging directory can itself consume the available slack.
        self.admit(&job, pass.estimate, expires)?;
        let mut interrupted = None;
        let pictures = match sharing {
            Some(Sharing::Across(pictures)) => Some(pictures),
            _ => None,
        };
        let (start, budget) = (self.start, self.budget);
        let mut cycle_frames = 0;
        let warm = pictures.is_some_and(|p| p.ready());
        let before = pictures.map_or(0, |p| p.hits());
        let result = crate::export_with_setup(
            &job,
            &mut |progress| {
                if interrupted.is_none() {
                    interrupted = self.progress(&job, index, progress).err();
                }
                interrupted.is_none()
            },
            crate::kept::RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.frontier_pictures = pictures.cloned();
                if matches!(sharing, Some(Sharing::WithinMovie)) {
                    let ready = || start.elapsed() < budget && !cancel.stopped.load(Ordering::Acquire);
                    cx.frontier_cycle = cx.timed(crate::pipeline::Stage::Render, || Cycle::new(cx, ready));
                }
            },
            |cx| {
                cycle_frames = cx.frontier_cycle.as_ref().map_or(0, Cycle::hits);
                if let Some(pictures) = pictures {
                    pictures.finish(cx);
                }
            },
        )
        .await;
        // Preserve real errors, including failures to clean up after a stop.
        let mut report = match result {
            Err(ExportError::Cancelled) => return Err(interrupted.unwrap_or(Status::Cancelled)),
            Err(error) => return Err(Status::Failed(error)),
            Ok(report) => report,
        };
        if let Some(reason) = interrupted {
            return Err(reason);
        }
        self.remaining(&job)?;
        stage.validate(&job, &report).map_err(Status::Failed)?;
        let shared_frames = pictures.map_or(0, |p| p.hits().saturating_sub(before));
        let observations = if let Some(review) = review {
            if warm && shared_frames != report.frames {
                return Err(Status::Failed(invalid("audited pass did not consume the complete reference cache")));
            }
            let references = pictures.ok_or_else(|| Status::Failed(invalid("missing preview cache")))?;
            let measured = review.inspect(self, &job, &report, references)?;
            self.remaining(&job)?;
            stage.validate(&job, &report).map_err(Status::Failed)?;
            measured
        } else {
            Vec::new()
        };
        if fresh_path(requested).map_err(Status::Failed)? != destination {
            return Err(Status::Failed(io("movie destination changed during export")));
        }
        report.path = requested.to_owned();

        // No callbacks or awaits inside this gate. A link creates the whole
        // name or fails, even if another writer won it during the export.
        let _gate = self.cancel.commit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.remaining(&job)?;
        fs::hard_link(&stage.movie, destination).map_err(|e| Status::Failed(io(e)))?;
        let elapsed = self.start.elapsed();
        Ok(Publication { index, report, shared_frames, cycle_frames, observations, elapsed })
    }

    fn record(&mut self, publication: Publication, published: &mut Vec<Publication>, delivery: bool) -> Result<(), Status> {
        let late = publication.elapsed >= self.budget;
        let proceed = (self.notify)(Event::Published(&publication));
        published.push(publication);
        if late || (!delivery && self.start.elapsed() >= self.budget) {
            return Err(Status::Deadline);
        }
        if !proceed && !delivery {
            return Err(Status::Cancelled);
        }
        Ok(())
    }

    async fn execute(&mut self, passes: Vec<Pass<'_>>, cache_bytes: usize, published: &mut Vec<Publication>) -> Status {
        let Some(delivery) = passes.last() else {
            return Status::Invalid { index: 0, error: invalid("missing delivery") };
        };
        let mut destinations = Vec::new();
        let mut seen = HashSet::new();
        for (index, pass) in passes.iter().enumerate() {
            if let Err(reason) = self.remaining(&pass.job) {
                return reason;
            }
            let target = match preflight(pass, &delivery.job) {
                Ok(path) => path,
                Err(error) => return Status::Invalid { index, error },
            };
            // Conservatively reject case-only differences even on a sensitive
            // volume. A preview must not occupy the delivery name.
            if !seen.insert(target.to_string_lossy().to_lowercase()) {
                return Status::Invalid { index, error: invalid("each movie needs a different destination") };
            }
            destinations.push(target);
        }

        let count = passes.len();
        let mut pictures = if count > 1 && cache_bytes > 0 && passes.iter().all(|p| Pictures::compatible(&p.job, &delivery.job)) {
            let limit = passes.iter().filter_map(|p| p.job.options.cache_budget).fold(cache_bytes, usize::min);
            Pictures::new(&delivery.job, limit, false)
        } else {
            None
        };
        for (index, (pass, destination)) in passes.into_iter().zip(destinations).enumerate() {
            let publication = match self.export(index, pass, &destination, None, pictures.as_ref().map(Sharing::Across), None).await {
                Ok(p) => p,
                Err(reason) => return reason,
            };
            if pictures.as_ref().is_some_and(|p| !p.ready()) {
                pictures = None;
            }
            if let Err(reason) = self.record(publication, published, index + 1 == count) {
                return reason;
            }
        }
        Status::Delivered
    }
}

/// Export previews from cheapest to most useful, then the explicit delivery.
/// Supply no previews for direct delivery. Order and quality are the caller's
/// choice. Every job must use strict footage, the same project, composition
/// and nonempty span, and an unused native movie path in a stable, trusted
/// directory supporting hard links. Diagnostic logs stay private to staging.
/// Keep footage and other external inputs stable throughout the request.
///
/// The budget runs from first poll through publication, including preflight,
/// previous passes and callbacks before the commit. Blocking
/// work can run over. A job's own stop flag remains cooperative. Use
/// [`Cancellation::cancel`] to synchronize a cross-thread stop with commit.
pub async fn export_frontier_async<'a>(
    previews: Vec<Pass<'a>>,
    delivery: Pass<'a>,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    export_shared_async(previews, delivery, 0, budget, cancel, notify).await
}

/// Ordered deadline export with a request-local cache of complete encoder
/// inputs. Supply an upper bound in bytes. Incompatible passes or insufficient
/// memory fall back to ordinary rendering. Only generated CPU H.264 movies
/// with matching render settings and full-span storage are eligible.
pub async fn export_shared_async<'a>(
    mut previews: Vec<Pass<'a>>,
    delivery: Pass<'a>,
    cache_bytes: usize,
    budget: Duration,
    cancel: &Cancellation,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    let mut run = Run { start: Instant::now(), budget, cancel, notify };
    let delivery_index = previews.len();
    previews.push(delivery);
    let mut published = Vec::new();
    let status = run.execute(previews, cache_bytes, &mut published).await;
    run.finish(status, delivery_index, published)
}

fn invalid(reason: &str) -> ExportError {
    ExportError::Unsupported(reason.into())
}

fn preflight(pass: &Pass<'_>, delivery: &Job<'_>) -> crate::Result<PathBuf> {
    let job = &pass.job;
    if job.options.fragmented_mp4.is_some_and(|mode| mode.stream.is_some()) {
        return Err(invalid("deadline candidates cannot publish provisional MP4 streams"));
    }
    if pass.estimate.is_zero() {
        return Err(invalid("a complete movie needs a positive time estimate"));
    }
    if !std::ptr::eq(job.project, delivery.project) || job.comp != delivery.comp {
        return Err(invalid("movies must use the same project and composition"));
    }
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    validate_span(job, delivery, comp)?;
    if !job.output.format.is_movie() || !job.options.strict_footage || job.sink.is_some() || job.options.staged_timeline {
        return Err(invalid("deadline export requires strict, single-file native movie jobs"));
    }
    if job.options.storage.is_some() || !job.options.overflow.is_empty() || job.options.log != RenderLog::ErrorsOnly {
        return Err(invalid("deadline export does not support storage redirection or additional output logs"));
    }
    if job.output.channels == Channels::Rgba && !job.output.supports_alpha() {
        return Err(invalid("the selected movie cannot store the requested alpha channel"));
    }
    fresh_path(job.path)
}

fn fresh_path(requested: &str) -> crate::Result<PathBuf> {
    let path = Path::new(requested);
    let name = path.file_name().and_then(|n| n.to_str()).filter(|n| !n.trim().is_empty() && requested.ends_with(*n));
    let name = name.ok_or_else(|| invalid("missing movie file name"))?;
    #[cfg(windows)]
    if name.contains(':') || name.ends_with([' ', '.']) {
        return Err(invalid("ambiguous movie file name"));
    }
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let destination = folder.canonicalize().map_err(io)?.join(name);
    match fs::symlink_metadata(&destination) {
        Ok(_) => Err(io(format!("movie destination already exists: {requested}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(destination),
        Err(e) => Err(io(e)),
    }
}

fn validate_span(job: &Job<'_>, delivery: &Job<'_>, comp: &Comp) -> crate::Result<()> {
    use effectcraft_project::limits::{MAX_FPS, MAX_SIZE, MIN_FPS};
    if comp.duration.0 <= 0 || !(1..=MAX_SIZE).contains(&comp.width) || !(1..=MAX_SIZE).contains(&comp.height) {
        return Err(invalid("invalid composition duration or dimensions"));
    }
    let (start, end) = job.settings.span(comp);
    if start >= end || (start, end) != delivery.settings.span(comp) || job.settings.pulldown_origin.is_some() {
        return Err(invalid("each job must cover the complete nonempty delivery span"));
    }
    let valid_rate = |rate: effectcraft_time::FrameRate| {
        (1..=i64::from(u32::MAX)).contains(&rate.num) && (1..=i64::from(u32::MAX)).contains(&rate.den) && (MIN_FPS..=MAX_FPS).contains(&rate.as_f64())
    };
    if !valid_rate(comp.frame_rate) || job.settings.frame_rate.is_some_and(|rate| !valid_rate(rate)) || !(0.01..=4.0).contains(&job.settings.resolution) {
        return Err(invalid("invalid movie frame rate or resolution"));
    }
    Ok(())
}

/// The exporter publishes inside this private directory. Keep the native
/// streaming writer and caches, with no second movie-sized buffer or copy.
struct Stage {
    dir: PathBuf,
    movie: String,
    #[cfg(unix)]
    identity: fs::File,
    #[cfg(not(unix))]
    identity: same_file::Handle,
}

impl Stage {
    fn new(destination: &Path) -> crate::Result<Self> {
        let parent = destination.parent().ok_or_else(|| invalid("missing movie folder"))?;
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = builder.prefix(".effectcraft-frontier-").tempdir_in(parent).map_err(io)?;
        let movie = temp.path().join("movie").into_os_string().into_string().map_err(|_| invalid("movie folder needs a UTF-8 path"))?;
        #[cfg(unix)]
        let identity = fs::File::open(temp.path()).map_err(io)?;
        #[cfg(not(unix))]
        let identity = same_file::Handle::from_path(temp.path()).map_err(io)?;
        Ok(Self { dir: temp.keep(), movie, identity })
    }

    fn verify(&self) -> crate::Result<()> {
        let meta = fs::symlink_metadata(&self.dir).map_err(io)?;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            let held = self.identity.metadata().map_err(io)?;
            (meta.dev(), meta.ino()) == (held.dev(), held.ino())
        };
        #[cfg(not(unix))]
        let same = self.identity == same_file::Handle::from_path(&self.dir).map_err(io)?;
        if !meta.is_dir() || !same {
            return Err(io("movie staging directory changed during export"));
        }
        Ok(())
    }

    fn validate(&self, job: &Job<'_>, report: &Report) -> crate::Result<()> {
        self.verify()?;
        let meta = fs::symlink_metadata(&self.movie).map_err(io)?;
        let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
        if !meta.is_file() || report.path != self.movie || report.bytes == 0 || report.bytes != meta.len() || !report.overflow.is_empty() {
            return Err(io("missing or inconsistent staged movie"));
        }
        if report.frames != job.settings.frame_count(comp)
            || (report.width, report.height) != crate::output_size(comp, job.settings, job.output)
            || report.audio != wants_audio(job)
        {
            return Err(invalid("movie does not match the requested frame count, dimensions or audio"));
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Never recursively remove a directory, or touch a requested destination.
        if let Err(error) = self.verify() {
            log::warn!("Cannot clean up staged movie: {error}");
            return;
        }
        for path in [&self.movie, &crate::render_queue::log_path(&self.movie)] {
            if let Err(error) = fs::remove_file(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("Cannot remove {path}: {error}");
            }
        }
        if let Err(error) = fs::remove_dir(&self.dir) {
            log::warn!("Cannot remove {}: {error}", self.dir.display());
        }
    }
}

#[cfg(test)]
mod tests;
