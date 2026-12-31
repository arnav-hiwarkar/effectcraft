//! Render Queue jobs: render a composition's time span and write it through an output module.
//!
//! | Format | Container / files | Video | Alpha | Audio |
//! |---|---|---|---|---|
//! | H.264 | MP4 | `craft_video::h264` High, 8-bit 4:2:0 BT.709 limited, VBR | no | AAC-LC (`craft_audio::aac`), mono/stereo |
//! | ProRes | QuickTime MOV | FilmCraft ProRes 422 Proxy/LT/422/HQ, 10-bit; 4444/4444 XQ 12-bit 4:4:4 | 4444 (16-bit alpha coding) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | Uncompressed | QuickTime MOV (`raw `) | 8-bit RGB (depth 24, rows padded to even bytes) or ARGB (depth 32) | RGB + Alpha (straight or premultiplied) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | PNG / JPEG / TIFF sequence | one file per frame | 8-bit, optionally 16-bit for PNG and TIFF | PNG, TIFF | — |
//! | OpenEXR sequence | one file per frame, scan lines | 32-bit float (default) or half float, linear light, premultiplied; compression None, RLE, ZIPS, ZIP (default), PIZ, PXR24, B44, B44A, DWAA, DWAB | yes | — |
//! | Targa sequence | one file per frame | uncompressed 8-bit: 24-bit RGB, 32-bit RGB + Alpha (8 alpha bits), 8-bit grey for Alpha; top-left origin | yes (straight or premultiplied) | — |
//! | Animated GIF | GIF89a | 256-colour palette per frame (NeuQuant) | 1-bit | — |
//! | WebM | WebM (Matroska) | VP9 profile 0 (`craft_video::vp9`: key + inter frames, a key frame every 2 s, loop filter), 8-bit 4:2:0; or AV1 (`craft_video::av1`) | VP9 alpha (BlockAdditional) | Opus (`craft_audio::opus::Encoder`: SILK / hybrid / CELT by bitrate and application), 48 kHz |
//! | HEVC | MP4 (`hvc1`) | `craft_video::hevc` Main / Main 10 4:2:0, I + P slices, bitrate or constant quality, level, key-frame interval | no | AAC-LC (`craft_audio::aac`) |
//! | AV1 | MP4 (`av01`) | `craft_video::av1` Main 8/10-bit 4:2:0, key + inter frames | no | AAC-LC (`craft_audio::aac`) |
//! | WAV / AIFF | RIFF WAVE (RF64 past 4 GiB) / AIFF (AIFF-C for float; past 4 GiB an error) | — | — | PCM 16/24-bit or 32-bit float, mono/stereo (audio only) |
//!
//! Every frame goes through the internal `pipeline` module: the Render Settings overrides (Effects, Solo Switches,
//! Guide Layers, Frame Blending, Motion Blur, Color Depth), field rendering (two fields half a
//! frame apart woven line by line, with optional 3:2 pulldown from film frames at 4/5 of the
//! rate), then the Output Module's Crop (edges or the region of interest) and Resize. Channels
//! may be RGB, RGB + Alpha (straight or premultiplied) or the alpha matte alone. With Use Storage
//! Overflow and a [`StorageQuota`] hook, files that don't fit go to the overflow folders. A
//! render log (Errors Only / Plus Settings / Plus Per Frame Info) is written next to the output.
//!
//! Frames render in batches limited by thread count and estimated memory, then go to
//! the encoder in order. They share the job's layer cache, as viewer frames share the viewer's:
//! static and transform-only layers render once per job. Progress is reported after each batch (and, while closed GOPs
//! encode in parallel, after each pass over them, counting the frames encoded) through a callback that can cancel
//! the job by returning `false`. With [`JobOptions::kept`], frames and closed groups of frames that an earlier job encoded
//! from the same pictures with the same settings are taken from the disk cache instead. The default encoders and muxer use FilmCraft's pure-Rust crates.
//! A native host may explicitly provide a separate H.264 or HEVC encoder. The host still owns the destination.
//!
//! H.264 requires even dimensions: odd output sizes are cropped by one pixel (padded when the
//! output is a single pixel wide/high).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod admission;
pub mod cert;
pub mod content;
#[cfg(not(target_arch = "wasm32"))]
pub mod credits;
mod cuts;
pub use cuts::export_cut_groups_async;
mod deep;
mod egraph;
mod encode;
pub mod encoder_helper;
pub mod exr_out;
mod forecast;
pub mod frontier;
mod gop;
pub mod grain;
mod hardware;
#[cfg(not(target_arch = "wasm32"))]
pub mod hardware_calibration;
mod hevc_av1;
mod intermediate;
pub mod jnd;
mod kept;
pub mod lattice;
mod out;
#[cfg(target_os = "linux")]
pub mod peak;
mod pipeline;
pub mod plan;
mod png_arena;
mod png_cycle;
mod preset;
mod prior;
#[cfg(not(target_arch = "wasm32"))]
pub mod qos;
#[cfg(not(target_arch = "wasm32"))]
pub mod resources;
mod reuse;
mod sequence_census;
mod sequence_encode;
mod sequence_matte;
mod switch;
#[doc(hidden)]
pub use reuse::REUSE_HITS;
pub mod shot;
pub mod skip;
#[cfg(not(target_arch = "wasm32"))]
pub mod smart_speculative;
#[cfg(not(target_arch = "wasm32"))]
pub mod speculate;
mod uncompressed;
mod webm;
mod webm_av1;
#[cfg(not(target_arch = "wasm32"))]
pub use webm::pcm::export_pcm_fanout;
#[cfg(not(target_arch = "wasm32"))]
pub use webm_av1::fanout::{
    StagedFile, StagedMovie, StagedWebm, export_av1_copies, export_av1_fanout, export_av1_ladder, export_av1_superres_ladder, export_mp4_copies,
};

#[derive(Default)]
struct Fanout<'a> {
    packets: Option<&'a mut dyn encode::Av1Muxes>,
    ladder: Option<&'a mut dyn webm_av1::Renditions>,
    pcm: Option<&'a mut dyn webm::PcmOutputs>,
}

use web_time::Instant;

use effectcraft_project::render_queue::{
    AudioOutput, Channels, OutputFormat, OutputModule, RenderLog, RenderQuality, RenderSettings, RenderTiming, sequence_path,
};
use effectcraft_project::{Comp, ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::{ExprHost, FootageSource};

pub use effectcraft_project::render_queue;
pub use effectcraft_project::render_queue::StorageQuota;
pub use encode::fragment::{FragmentStream, FragmentedMp4, ResumingStream};
pub use hardware::{
    HardwareCodec, HardwareJob, HardwarePacket, HardwareRefusal, HardwareRequest, HardwareVideo, HevcOrder, ReorderedAv1, SharedI420, WeakI420,
    av1_sample_is_key,
};
pub use intermediate::ProResIntermediate;
#[cfg(feature = "sealed-track")]
pub use intermediate::avc::sealed::{SealedAvcTrack, TrackMismatch};
pub use intermediate::avc::{AvcEligibility, AvcIntermediate};
pub use out::{Sink, SinkBudget};
pub(crate) use pipeline::Cx;
pub use pipeline::{CACHE_BUDGET, GPU_INFLIGHT_MAX, RENDERER_ENV, auto_gpu_frames, pick_renderer};
pub use plan::{Currency, Decision, DeliveryPlan, ExportPlan, ExportRequest, Platform, Receipt, Refusal, Segment, Segments, compile};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("composition not found")]
    NoComp,
    #[error("cancelled")]
    Cancelled,
    #[error("i/o: {0}")]
    Io(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("{0}")]
    Unsupported(String),
}

impl ExportError {
    /// This error, also naming an output file the failed export could not remove (`why`:
    /// `"<path>: <error>"`). The variant stays; a cancel becomes the removal's i/o error, as a
    /// cancel whose files cannot be removed did not finish cleanly.
    fn with_unremoved(self, why: &str) -> Self {
        match self {
            ExportError::Cancelled => ExportError::Io(format!("cannot remove cancelled output {why}")),
            ExportError::Io(e) => ExportError::Io(format!("{e}; cannot remove partial output {why}")),
            ExportError::Encode(e) => ExportError::Encode(format!("{e}; cannot remove partial output {why}")),
            ExportError::Unsupported(e) => ExportError::Unsupported(format!("{e}; cannot remove partial output {why}")),
            // Fails before any file is opened.
            ExportError::NoComp => ExportError::NoComp,
        }
    }
}

pub type Result<T> = std::result::Result<T, ExportError>;

fn io(e: impl std::fmt::Display) -> ExportError {
    ExportError::Io(e.to_string())
}

/// One export: a comp, its Render Settings and Output Module, and the resolved output path.
pub struct Job<'a> {
    pub project: &'a Project,
    pub footage: &'a dyn FootageSource,
    pub expr: Option<&'a dyn ExprHost>,
    /// GPU compositor: used for every frame of the job when the project's renderer is Mercury
    /// GPU Acceleration (frames it declines render on the CPU).
    pub accel: Option<&'a dyn effectcraft_render::Accelerator>,
    pub comp: ItemId,
    pub settings: &'a RenderSettings,
    pub output: &'a OutputModule,
    /// Output file. For image sequences a run of `#` (or `[#####]`) becomes the frame number; a
    /// path without one gets `_NNNNN` before the extension.
    pub path: &'a str,
    /// Hand finished files to this instead of writing them to disk (web downloads, tests).
    pub sink: Option<&'a Sink>,
    /// Settings ▸ General ▸ Switches Affect Nested Comps (see `RenderOpts::nested_switches`).
    pub nested_switches: bool,
    /// Render log, storage overflow.
    pub options: JobOptions<'a>,
}

/// Job options beyond the Render Settings and Output Module.
#[derive(Default)]
pub struct JobOptions<'a> {
    /// Optional one-shot idle handoff for this output only.
    #[cfg(not(target_arch = "wasm32"))]
    pub idle: Option<&'a speculate::IdleExport>,
    /// Opt in to bounded, forward-only video MP4 fragments with optional
    /// early delivery. The default remains a progressive, seekable movie.
    pub fragmented_mp4: Option<FragmentedMp4<'a>>,
    /// Stop when neither the continuous vector nor its fallback produced a frame, or a
    /// required movie (footage or proxy) could not be opened or decoded.
    pub strict_footage: bool,
    /// Render Queue stop requests can arrive after the last progress callback,
    /// while an export is replacing existing files. HEVC also checks it between
    /// progress callbacks, while it re-encodes a reused group's frames.
    pub stop: Option<&'a std::sync::atomic::AtomicBool>,
    /// The render log written next to the output.
    pub log: RenderLog,
    /// What the log calls the job (e.g. "#2 Main Comp").
    pub label: String,
    /// A staged timeline movie can acquire another owner before the encoder returns.
    /// Keep the staging folder's contents on cancellation or failure.
    pub staged_timeline: bool,
    /// Free-space hook for Use Storage Overflow (`None`: never full).
    pub storage: Option<&'a dyn StorageQuota>,
    /// Overflow folders, in order.
    pub overflow: Vec<String>,
    /// Layer caches shared by the consecutive jobs of a Render Queue run (#3335): the job
    /// renders through them instead of fresh ones, and leaves the accelerator's pooled working
    /// textures for the next job (whoever holds the caches calls
    /// [`effectcraft_render::Accelerator::render_end`] after the last one). `None`: the job
    /// starts cold and trims the pool when it ends, as a one-off export does.
    pub caches: Option<JobCaches<'a>>,
    /// Optional owner of [`Job::project`]. Reused only when it points to that
    /// exact project, including when a host derives another job from these options.
    pub project_snapshot: Option<&'a std::sync::Arc<Project>>,
    /// The compositor of the job's frames (`Backend::Gpu` or `Backend::Cpu`; `Auto` counts as unset), shared by the output modules of
    /// one queue item: when it holds a choice the job renders on it; otherwise the job stores
    /// the compositor it chose there, so the item's other output modules encode the same
    /// frames. `None`: the job decides alone.
    pub renderer: Option<&'a std::sync::Mutex<Option<effectcraft_render::Backend>>>,
    /// The saved-matte warning shared by the output modules of one item. One-off jobs keep
    /// their own warning.
    pub object_matte_warning: Option<&'a std::sync::Once>,
    /// Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once: 1 to 3, or `None` for Auto (from
    /// the device memory a frame measured, #3335). `EFFECTCRAFT_GPU_INFLIGHT` overrides it.
    pub gpu_frames: Option<usize>,
    /// Available system RAM in bytes, read fresh. Read when Auto settles its CPU frames in
    /// flight, after a GPU frame has measured its memory and the job's caches, batch and
    /// footage have taken theirs. Unknown memory leaves CPU frames uncapped.
    pub free_memory: Option<&'a (dyn Fn() -> Option<u64> + Sync)>,
    /// Like [`JobOptions::free_memory`], but it may answer from a reading a few seconds old, so
    /// a job need not start a system query. Batch admission reads it before allocation.
    /// The opt-in integrated Metal scheduler can read it again between batches. Missing
    /// readings limit speculative work. Both use `free_memory` if this hook is absent.
    /// The CPU frame cap always uses the fresh hook.
    pub recent_free_memory: Option<&'a (dyn Fn() -> Option<u64> + Sync)>,
    /// What each of the job's own two layer caches (one per compositor) may hold when it has no
    /// Render Queue run's caches (#3941): the session's budget for an export's caches. Both are
    /// in the memory accountant's common budget, so together with the other caches they stay
    /// within it. `None`: [`CACHE_BUDGET`].
    pub cache_budget: Option<usize>,
    /// Where the job keeps what it encodes, and finds what earlier jobs did: frames and groups of
    /// frames whose pictures and output settings are the same are taken from there. Used by
    /// strict jobs that write files. [`export`] and [`export_async`] reuse rate-controlled
    /// streams only as a whole. An edit that changes a picture invalidates that history.
    /// With `EFFECTCRAFT_TESSERA_REVISION_INPUTS=1` eligible CPU AVC jobs
    /// may also keep generated 8-bit pictures for edits. These still pass
    /// through the encoder and do not count as [`RenderTiming::reused_frames`].
    pub kept: Option<&'a effectcraft_render::disk_cache::DiskCache>,
    /// Most bytes a strict job with a [`Sink`] may hold before its module succeeds, counting
    /// files still being encoded (`None`: no limit). Going past it fails the job with no
    /// media delivery. Diagnostic logs, non-strict jobs and file-system jobs are exempt.
    pub strict_sink_budget: Option<u64>,
    /// Memory the job's [`Sink`] files may grow to, shared with any other job given the same
    /// budget (`None`: no limit). A write past it fails the job and nothing over budget is
    /// delivered. If rendering already failed, a diagnostic that does not fit is omitted
    /// without replacing that error. File-system jobs ignore the budget.
    pub sink_budget: Option<&'a SinkBudget>,
    /// Explicit host hook for one external H.264, HEVC or AV1 stream. Normal jobs leave this unset.
    /// Packet storage stays off unless the host permits complete built-in
    /// histories after an open refusal, before any rendering or input.
    pub hardware: Option<&'a dyn HardwareVideo>,
}

/// The layer caches of a Render Queue run (see [`JobOptions::caches`]): one per compositor,
/// because a buffer an effect made on the GPU is not the CPU's, and neither may stand in for
/// the other.
#[derive(Clone, Copy)]
pub struct JobCaches<'a> {
    pub gpu: &'a effectcraft_render::LayerCache,
    pub cpu: &'a effectcraft_render::LayerCache,
}

/// The compositor a job's frames render on: the GPU's (GPU Acceleration, with an
/// accelerator) or the CPU's frame-parallel one (Software Rendering). The whole job renders
/// on one of them, never a mix: the two differ slightly. A GPU project with an accelerator
/// measures both on its first frames and renders the job on the faster (#3335); the choice is
/// in the render log. `EFFECTCRAFT_RQ_RENDERER=gpu|cpu|auto` overrides the measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JobRenderer {
    Gpu,
    Cpu,
}

/// Progress after a batch of frames, or after a pass of parallel GOP encoding.
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub elapsed: f64,
}

impl Progress {
    pub fn fraction(&self) -> f64 {
        if self.total == 0 { 0.0 } else { self.done as f64 / self.total as f64 }
    }
    /// Estimated seconds remaining.
    pub fn remaining(&self) -> Option<f64> {
        (self.done > 0).then(|| self.elapsed / self.done as f64 * self.total.saturating_sub(self.done) as f64)
    }
}

/// What an export produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// The movie file, or the first file of a sequence.
    pub path: String,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    pub bytes: u64,
    pub audio: bool,
    /// The render log, when one was written.
    pub log: Option<String>,
    /// Files that went to an overflow folder.
    pub overflow: Vec<String>,
    /// Where the time went and what ran the job; the same as the summary line in the render log.
    pub timing: RenderTiming,
}

/// Formats this build can write (all of them; kept as the hook for optional encoders).
pub fn available_formats() -> Vec<OutputFormat> {
    OutputFormat::ALL.to_vec()
}

/// The size of the written frames for a job (crop, resize; H.264 rounds to even).
pub fn output_size(comp: &Comp, settings: &RenderSettings, output: &OutputModule) -> (u32, u32) {
    output.output_size(comp, settings)
}

/// Whether the format and audio settings request an audio track. MP4 omits
/// the track if the selected time span contains no complete audio sample.
pub fn wants_audio(job: &Job) -> bool {
    wants_audio_for(job, job.output)
}

fn wants_audio_for(job: &Job, output: &OutputModule) -> bool {
    output.format.supports_audio()
        && match output.audio {
            AudioOutput::On => true,
            AudioOutput::Off => false,
            AudioOutput::Auto => effectcraft_render::audio::comp_has_audio(job.project, job.comp),
        }
}

/// Run the export (blocking). `progress` is called after every batch and, while closed GOPs encode
/// in parallel, after each pass within one: `done` then includes frames encoded ahead of the muxer.
/// Returning `false` cancels.
pub fn export(job: &Job, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    effectcraft_render::passes::block_on(export_async(job, progress))
}

/// [`export`] as a future: with an accelerator whose readbacks are deferred (WebGPU in a
/// browser worker) every frame renders in passes, awaiting the device in between
/// ([`effectcraft_render::passes`]); otherwise it never waits and frames render in parallel
/// batches as in [`export`].
pub async fn export_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    export_continuous_async(job, progress).await
}

/// Explicit form of [`export_async`], with one continuous rate-control history for each movie.
/// A rated video is taken whole or encoded from the beginning. Independently
/// encoded frames and constant-quality groups can still be reused after edits.
pub async fn export_continuous_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(idle) = job.options.idle
        && let Some(ticket) = idle.claim(job)
    {
        let reader = Job {
            options: JobOptions {
                idle: None,
                kept: Some(ticket.cache()),
                label: job.options.label.clone(),
                overflow: job.options.overflow.clone(),
                ..job.options
            },
            ..*job
        };
        let mut guarded = |p: &Progress| ticket.current() && progress(p) && ticket.current();
        return export_with_policy(&reader, &mut guarded, kept::RateReuse::Whole, false, None, |_| {}).await;
    }
    export_with_policy(job, progress, kept::RateReuse::Whole, false, None, |_| {}).await
}

/// Legacy comparison mode. Splice closed groups even across different rate-control
/// histories. After edits this can change decoded pictures, quality and size relative
/// to a fresh export. Use [`export`] for repeatable output.
pub fn export_spliced(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    effectcraft_render::passes::block_on(export_with_policy(job, progress, kept::RateReuse::Groups, false, None, |_| {}))
}

/// As [`export_continuous_async`], but each keyframe interval of an H.264 or rate-controlled
/// AV1 MP4 is encoded alone, at the movie's bitrate. After an edit the other groups are
/// taken from the cache and the file is still the one a new export writes. A group cannot spend
/// what a quieter one saved, so quality and size differ from a continuous encode.
/// Native H.264 Auto can instead measure a bounded set of recurring graphics
/// groups and reuse their packets privately. The timed choice can change across runs.
/// Other outputs are made as by [`export_continuous_async`].
pub async fn export_even_groups_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    export_with_policy(job, progress, kept::RateReuse::Whole, true, None, |_| {}).await
}

/// Like [`export_continuous_async`], opting into disk-backed complete histories for
/// privately staged, rate-controlled MP4. Cache capacity and free space can still
/// prevent reuse. Other formats and independent groups keep their usual limits.
#[cfg(not(target_arch = "wasm32"))]
pub async fn export_continuous_spill_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    export_with_policy(job, progress, kept::RateReuse::Spill, false, None, |_| {}).await
}

/// Export normally, then offer metadata for one explicitly selected output
/// frame to a separate receiver. Grain is always rendered into the picture.
/// A receiver failure is reported separately from successful movie delivery.
pub async fn export_grain_sample_async(
    job: &Job<'_>,
    progress: &mut dyn FnMut(&Progress) -> bool,
    frame: u64,
    receiver: &mut dyn grain::Receiver,
) -> Result<(Report, grain::RetentionReceipt)> {
    let mut metadata = Err(grain::Unavailable::NoPicture);
    let report = export_with_policy(job, progress, kept::RateReuse::Whole, false, None, |cx| {
        let on = cx.choice().map_or(JobRenderer::Cpu, |choice| choice.renderer);
        metadata = grain::extract(&cx.renderer_on(on), cx.job, frame);
    })
    .await?;
    Ok((report, grain::deliver(metadata, Some(receiver))))
}

async fn export_with_policy(
    job: &Job<'_>,
    progress: &mut dyn FnMut(&Progress) -> bool,
    policy: kept::RateReuse,
    even_groups: bool,
    companions: Option<&mut dyn encode::Av1Muxes>,
    delivered: impl FnOnce(&Cx<'_>),
) -> Result<Report> {
    export_with_setup(job, progress, policy, even_groups, Fanout { packets: companions, ..Default::default() }, |_| {}, delivered).await
}

async fn export_with_setup(
    job: &Job<'_>,
    progress: &mut dyn FnMut(&Progress) -> bool,
    policy: kept::RateReuse,
    even_groups: bool,
    companions: Fanout<'_>,
    prepare: impl FnOnce(&mut Cx<'_>),
    delivered: impl FnOnce(&Cx<'_>),
) -> Result<Report> {
    // Idle preparation calls export_with directly. A public export holds
    // foreground priority through finalization, cancellation and teardown.
    #[cfg(not(target_arch = "wasm32"))]
    let _foreground = qos::foreground();
    let t0 = Instant::now();
    let mut cx = Cx::new(job);
    cx.even_groups = even_groups;
    prepare(&mut cx);
    // A configured provider may decline later, creating Kept during
    // movie admission. Preserve explicit spill permission across that
    // boundary, but never splice bitrate histories on fallback.
    cx.rate_reuse =
        if policy == kept::RateReuse::Groups && job.options.hardware.is_some() && hardware::takes(job.output.format) { kept::RateReuse::Whole } else { policy };
    // A job of a Render Queue run leaves the pooled working textures warm for the next one.
    let render = RenderEnd(job.accel.filter(|_| job.options.caches.is_none()));
    if let Some(a) = job.accel {
        a.render_begin();
    }
    // (dropped before `render`: an export that panics leaves none of the files it opened)
    let mut outputs = RemoveOutputs(Some(&cx));
    let mut r = export_with(&cx, progress, t0, companions).await;
    if let Err(error) = check_vector_draw(&cx.vector_failure) {
        // A parent composition or effect may have cached a partial frame.
        if let Some(caches) = &job.options.caches {
            caches.cpu.clear();
            caches.gpu.clear();
        }
        r = r.and(Err(error));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if r.is_ok() && cx.kept.get().is_some_and(|kept| !kept.replay_valid()) {
        r = Err(io("source changed while replaying cached video"));
    }
    if r.is_ok() && cx.linked_samples.get().is_some() && cx.source_link.as_ref().is_some_and(|link| !link.current(job)) {
        r = Err(io("source changed while copying AVC groups"));
    }
    if r.is_ok()
        && (job.sink.is_none() || job.options.strict_footage)
        && let Err(e) = cx.publish_replacements()
    {
        r = Err(e);
    }
    outputs.0 = None;
    drop(render);
    let wall = t0.elapsed().as_secs_f64();
    // (what a failed export got done: its render log carries the line too, with the compositor)
    let mut unfinished = None;
    if let Err(e) = &r {
        // A stopped or failed export gets its line too: slow ones are the ones people stop.
        let how = if matches!(e, ExportError::Cancelled) { "stopped" } else { "failed" };
        let t = cx.timing(wall, 0);
        log::info!(target: "effectcraft_export", "{}: {}", cx.job.options.label, t.summary_of_unfinished(how));
        unfinished = Some(t);
    }
    // Remove partial outputs before writing the separate diagnostic log.
    // A staged replacement leaves the previous deliverable in place.
    let cancelled = matches!(r, Err(ExportError::Cancelled));
    r = r.map_err(|e| match cleanup_outputs(&cx) {
        None => e,
        Some(why) => e.with_unremoved(&why),
    });
    if cancelled {
        return r;
    }
    let timing = r.as_mut().ok().map(|rep| {
        let mut timing = cx.timing(wall, rep.frames);
        timing.movie = rep.timing.movie.take();
        if timing.frames > 0
            && timing.reused_frames == timing.frames
            && let Some(movie) = &mut timing.movie
        {
            movie.choice = render_queue::EncoderChoice::CachedVideo;
        }
        timing
    });
    if let Some(t) = &timing {
        log::info!(target: "effectcraft_export", "{}: {}", cx.job.options.label, t.summary());
    }
    if let Some(census) = effectcraft_render::raster_census::report() {
        log::info!(target: "effectcraft_export", "{}: {census}", cx.job.options.label);
    }
    let log = cx.write_log(&r, wall, timing.as_ref().or(unfinished.as_ref()))?;
    if let Ok(rep) = &mut r {
        rep.timing = timing.unwrap_or_default();
        rep.log = log;
        rep.overflow = cx.overflowed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        delivered(&cx);
    }
    r
}

/// Calls [`effectcraft_render::Accelerator::render_end`] when dropped: after the export, and
/// also when it panics or its future is dropped (a browser worker aborting it).
struct RenderEnd<'a>(Option<&'a dyn effectcraft_render::Accelerator>);

impl Drop for RenderEnd<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.0 {
            a.render_end();
        }
    }
}

/// Removes the files an export opened when dropped armed: when the export panics, or its
/// future is dropped before it finished (a browser worker aborting it). Disarmed once
/// `export_with` returns; `export_async` handles its result itself.
struct RemoveOutputs<'a, 'b>(Option<&'a Cx<'b>>);

fn cleanup_outputs(cx: &Cx<'_>) -> Option<String> {
    if cx.job.options.staged_timeline {
        return None;
    }
    cx.remove_written_outputs()
}

impl Drop for RemoveOutputs<'_, '_> {
    fn drop(&mut self) {
        if let Some(cx) = self.0
            && let Some(why) = cleanup_outputs(cx)
        {
            log::warn!(target: "effectcraft_export", "{}: cannot remove partial output {why}", cx.job.options.label);
        }
    }
}

async fn export_with(cx: &Cx<'_>, progress: &mut dyn FnMut(&Progress) -> bool, t0: Instant, companions: Fanout<'_>) -> Result<Report> {
    use plan::Writer;

    let comp = cx.comp().ok_or(ExportError::NoComp)?;
    let plan = ExportPlan::resolve(comp, cx.settings, cx.output, cx.project.settings.bit_depth);
    plan.validate_channels()?;
    if let Some(host) = cx.job.expr {
        cx.planned_expr.get_or_init(|| plan.expression_graph(&cx.project, cx.job.comp, host));
    }
    let total = plan.frames();
    encode::fragment::validate(cx.job, total)?;
    let movie = cx.output.format.is_movie().then(|| forecast::Movie::new(cx, comp));
    let mut st = State { t0, total, done: 0, progress, vector_failure: &cx.vector_failure, movie };
    st.advance(0)?;
    let (w, h) = plan.coded_size();
    hardware::check_format(cx)?;
    let mut report = match plan.writer() {
        Writer::IsoMovie => {
            let copied = if let Some(link) = &cx.source_link {
                link.try_copy(cx, &mut st)?
            } else {
                cx.intermediate.as_ref().map(|m| m.try_copy(cx, comp, &mut st)).transpose()?.flatten()
            };
            match copied {
                Some(copied) => copied,
                None => encode::movie(cx, comp, w, h, &mut st, companions.packets).await?,
            }
        }
        Writer::Gif => gif_export(cx, comp, w, h, &mut st).await?,
        Writer::WebM if cx.output.webm_codec == render_queue::WebmVideoCodec::Av1 => webm_av1::webm_av1(cx, comp, w, h, &mut st, companions.ladder).await?,
        Writer::WebM => webm::webm(cx, comp, w, h, &mut st).await?,
        Writer::Wav => webm::audio_file(cx, comp, false, &mut st, companions.pcm)?,
        Writer::Aiff => webm::audio_file(cx, comp, true, &mut st, companions.pcm)?,
        Writer::Sequence => sequence(cx, comp, w, h, &mut st).await?,
    };
    report.seconds = t0.elapsed().as_secs_f64();
    report.timing.movie = st.movie.map(|movie| movie.finish(cx.passed_through.get().is_some()));
    report.frames = total;
    (report.width, report.height) = (w, h);
    Ok(report)
}

/// A strict render fails on a movie or picture it cannot decode or draw. The message starts as the
/// render preflight's refusal does, so a queue item can tell it apart and offer to render it anyway.
fn check_vector_draw(failure: &std::sync::OnceLock<String>) -> Result<()> {
    match failure.get() {
        Some(why) => Err(ExportError::Unsupported(format!(
            "{} {}. Relink it, or render it anyway: use Render Anyway in the Render Queue panel, or render with allowMissing (--allow-missing in the CLI).",
            effectcraft_project::render_queue::RenderStatus::FOOTAGE_REFUSAL,
            why.trim_end_matches('.')
        ))),
        None => Ok(()),
    }
}

pub(crate) struct State<'p> {
    movie: Option<forecast::Movie>,
    vector_failure: &'p std::sync::OnceLock<String>,
    t0: Instant,
    total: u64,
    done: u64,
    progress: &'p mut dyn FnMut(&Progress) -> bool,
}

impl State<'_> {
    fn snapshot(&self) -> Progress {
        Progress { done: self.done, total: self.total, elapsed: self.t0.elapsed().as_secs_f64() }
    }
    /// Count `n` more frames; `Err(Cancelled)` when the callback says stop.
    pub(crate) fn advance(&mut self, n: u64) -> Result<()> {
        check_vector_draw(self.vector_failure)?;
        #[cfg(target_os = "linux")]
        peak::enforce()?;
        self.done += n;
        let p = self.snapshot();
        if !(self.progress)(&p) {
            return Err(ExportError::Cancelled);
        }
        if let Some(movie) = self.movie.as_mut().filter(|movie| movie.observing()) {
            movie.observe(&p, self.t0.elapsed().as_secs_f64());
        }
        Ok(())
    }
}

/// Crop/pad 8-bit RGBA to `w`×`h` (codec rounding).
pub(crate) fn fit(px: Vec<u8>, iw: u32, ih: u32, w: u32, h: u32) -> Vec<u8> {
    if iw == w && ih == h {
        return px;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h.min(ih) as usize {
        let n = w.min(iw) as usize * 4;
        out[y * w as usize * 4..y * w as usize * 4 + n].copy_from_slice(&px[y * iw as usize * 4..y * iw as usize * 4 + n]);
    }
    out
}

/// The comp frame number of output frame 0 (sequence numbering follows comp frames, like AE).
fn first_frame_number(job: &Job, comp: &Comp) -> i64 {
    job.settings.first_frame(comp)
}

fn sequence_parallel(fmt: OutputFormat, output_bits: u32) -> bool {
    !cfg!(target_arch = "wasm32")
        && (matches!(fmt, OutputFormat::ExrSequence | OutputFormat::TargaSequence) || (fmt == OutputFormat::PngSequence && output_bits == 8))
        && std::env::var_os("EFFECTCRAFT_SEQUENCE_PARALLEL").is_some_and(|v| v == "1")
}

/// Whether a lone PNG frame may seed the held-file slot (see `sequence`).
fn single_png_eligible(cx: &Cx<'_>, fmt: OutputFormat, span: (u64, u64), reuse_none: bool) -> bool {
    let (i, end) = span;
    end == i + 1
        && fmt == OutputFormat::PngSequence
        && !cfg!(target_arch = "wasm32")
        && cx.sink.is_none()
        && cx.options.kept.is_none()
        && reuse_none
        && !cx.deferred()
        && cx.sound()
        && cx.choice().is_some_and(|c| c.renderer == JobRenderer::Cpu || cx.accel.is_some_and(|a| a.available()))
}

/// The census `parts`/`slot` labels for one sequence batch.
fn sequence_census_labels(
    cx: &Cx<'_>,
    parts: bool,
    streamed: bool,
    reuse: bool,
    proof: &'static str,
    cycle: bool,
    matte: bool,
) -> (&'static str, &'static str) {
    let parts = if parts {
        "enabled"
    } else if streamed {
        "streamed"
    } else if reuse {
        "rgba_slot"
    } else if proof != "eligible" {
        proof
    } else if cx.deferred() {
        "deferred"
    } else if cx.choice().is_some_and(|choice| choice.renderer == JobRenderer::Gpu) && cx.accel.is_some() {
        "gpu"
    } else if cx.project.settings.bit_depth != effectcraft_project::BitDepth::Bpc8 {
        "project_depth"
    } else if cx.output.resize.enabled {
        "resize"
    } else {
        "crop_or_layout"
    };
    let slot = if cycle {
        "period"
    } else if reuse {
        "rgba"
    } else if matte {
        "matte"
    } else {
        "none"
    };
    (parts, slot)
}

async fn sequence(cx: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    use rayon::prelude::*;
    let f0 = first_frame_number(cx, comp);
    let fmt = cx.output.format;
    let channels = cx.output.channels;
    // PNG16 already packs rows in parallel. Overlapping its compression
    // with more renders regressed all five matched-size probe pairs.
    let parallel = sequence_parallel(fmt, cx.output.output_bits());
    let png = sequence_encode::Png::for_format(fmt)?;
    let _ = cx.png.set(png);
    cx.check_replacement_room(f0, st.total)?;
    let window = admission::admit(cx, comp, st.total)?;
    let stream = kept::Stream::new(cx, comp, kept::StreamPlan::independent(st.total), || png.description());
    let earlier: std::collections::HashMap<u64, kept::Piece> =
        stream.iter().flat_map(|s| s.pieces()).filter(|p| matches!(p, kept::Piece::Kept { .. })).map(|p| (p.range().start, p)).collect();
    // A certified multi-picture period and the adjacent RGBA slot are mutually
    // exclusive. Otherwise keep the normal per-batch slot and hold behavior.
    // Preserve the cache's selected files, including when only part of the
    // sequence is warm. A cold cache can capture the proven repeats.
    let try_cycle = fmt == OutputFormat::PngSequence && earlier.is_empty() && switch::Exact::PngCycle.on();
    let mut after_probe = try_cycle && cx.choice().is_none();
    let mut cycle = if try_cycle && !after_probe { png_cycle::Cycle::new(cx, comp, st.total, 0) } else { None };
    let matte = if cycle.is_none() { sequence_matte::Matte::new(cx, (w, h), st.total, png) } else { None };
    let mut reuse = if cycle.is_none() { reuse::Reuse::<Vec<u8>>::new(cx, w, h, st.total, window.frames) } else { None };
    let mut held: Option<reuse::HeldFile> = None;
    #[cfg(not(target_arch = "wasm32"))]
    let mut replay = kept::RepeatFile::default();
    let mut previous_single = None;
    let mut pictures = pipeline::Held::new();
    let mut bytes = 0u64;
    let mut i = 0;
    while i < st.total {
        let mut census = cx.png_census.is_some().then(|| sequence_census::Batch::new(cx));
        // Auto may have chosen CPU in the last batch. Start one capture
        // at the next requested frame without disturbing another cache.
        if after_probe && cx.choice().is_some() {
            after_probe = false;
            if matte.is_none() && reuse.is_none() {
                cycle = png_cycle::Cycle::new(cx, comp, st.total, i);
            }
        }
        if let Some(seed) = cycle.take_if(|store| i == store.end())
            && let Some(replayed) = seed.replay(cx, stream.as_ref(), st, f0)?
        {
            if cx.png_census.is_some() {
                sequence_census::emit(format_args!("cycle first={i} end={}", st.total));
            }
            bytes += replayed;
            break;
        }
        // An incomplete seed leaves prior files intact. Continue normally.
        let limit = cycle.as_ref().map_or(st.total, png_cycle::Cycle::end);
        let end = (i + cx.choice().and_then(|_| cx.cpu_cap()).map_or(window.frames, |cap| window.frames.min(cap.max(1) as u64))).min(limit);
        let mut ks: Vec<u64> = (i..end).filter(|k| !(cx.settings.skip_existing && cx.frame_exists(&sequence_path(cx.path, f0 + *k as i64)))).collect();
        if let Some(c) = &mut census {
            c.skipped = end - i - ks.len() as u64;
        }
        // Let the in-memory hold and period paths finish their own runs.
        let recent = stream
            .as_ref()
            .filter(|s| earlier.len() as u64 != st.total && cycle.is_none() && held.is_none() && s.can_repeat_files())
            .map(|s| cx.timed(pipeline::Stage::Render, || s.recent_files(&ks, &earlier)))
            .unwrap_or_default();
        if let Some(stream) = stream.as_ref().filter(|_| !earlier.is_empty() || !recent.is_empty()) {
            let taken: Vec<Option<Result<u64>>> = cx.timed(pipeline::Stage::Render, || {
                let write = |k: u64, data: &[u8]| {
                    let place = cx.place(&sequence_path(cx.path, f0 + k as i64), data.len() as u64);
                    Some(cx.write_frame(&place, data))
                };
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(files) = replay.batch(stream, &ks, &earlier, &recent) {
                    return ks.par_iter().zip(files.into_par_iter()).map(|(&k, data)| write(k, data?)).collect();
                }
                let mut pending = ks.as_slice();
                let mut results = Vec::with_capacity(ks.len());
                while !pending.is_empty() {
                    let batch = stream.schedule(pending.iter().map(|k| earlier.get(k).or_else(|| recent.get(k)).copied()));
                    let (frames, rest) = pending.split_at(batch.len());
                    pending = rest;
                    let writes = frames.par_iter().zip(batch.into_par_iter()).map(|(k, read)| {
                        let unit = stream.read_file(read?, recent.contains_key(k))?;
                        write(*k, &unit.packets.first()?.data)
                    });
                    results.extend(writes.collect::<Vec<_>>());
                }
                results
            });
            let mut rest = Vec::new();
            for (k, taken) in ks.iter().zip(taken) {
                match taken {
                    // Another exporter can win after the initial Skip Existing scan.
                    // The destination is complete, but none of our cached bytes landed.
                    Some(Ok(0)) => {
                        if let Some(c) = &mut census {
                            c.skipped += 1;
                        }
                    }
                    Some(written) => {
                        bytes += written?;
                        if recent.contains_key(k) {
                            cx.sequence_repeats.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        } else {
                            stream.reused(1);
                        }
                    }
                    None => rest.push(*k),
                }
            }
            ks = rest;
        }
        if let Some(c) = &mut census {
            c.cached = end - i - c.skipped - ks.len() as u64;
        }
        let all = ks.clone();
        // Frames that show one picture are one file's bytes, written once per frame. (A strict
        // job into memory writes as it encodes, each file on its own budget.)
        let streamed = cx.sink.is_some() && cx.options.strict_footage;
        let runs = if streamed { ks.iter().map(|k| (None, vec![*k])).collect() } else { cx.timed(pipeline::Stage::Render, || cx.runs(comp, &ks)) };
        // A cache hit between two equal poses can make them neighbours
        // in runs. Keep neither encoded bytes nor pixels across a callback
        // without a self-contained final draw. Inspect before put_file
        // consumes the log. File-backed hits have their own validated path.
        let carry = std::sync::atomic::AtomicBool::new(stream.is_none());
        let write_all = |run: &[u64], data: &[u8]| -> Result<u64> {
            if let Some(stream) = &stream {
                if run.last().is_some_and(|k| k.checked_add(1) == Some(end))
                    && let Some(&first) = run.first()
                    && cx.kept.get().is_some_and(|kept| kept.self_contained(first))
                {
                    carry.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(store) = &cycle {
                    store.note_reads(cx, run);
                }
                stream.put_file(run, data);
            }
            sequence_encode::write_run(run, cx.options.stop, |k| cx.write_frame(&cx.place(&sequence_path(cx.path, f0 + k as i64), data.len() as u64), data))
        };
        let first = runs.first().and_then(|(key, _)| *key);
        // A known key already requires strict footage, a settled renderer and no per-frame
        // log. A skipped singleton has no first key. Leave disk-cache read provenance alone.
        let single = first.filter(|_| single_png_eligible(cx, fmt, (i, end), reuse.is_none()));
        // Try the first picture once. After a miss, wait for evidence of a hold before
        // keeping another file. Never look ahead of the next progress callback.
        let seed = single.is_some() && end < st.total && (i == 0 || single == previous_single);
        previous_single = single;
        let going_on = held.take().filter(|file| file.continues(first, single));
        if let (Some(file), Some((_, run))) = (&going_on, runs.first()) {
            if let Some(c) = &mut census {
                c.carried = run.len();
            }
            bytes += cx.timed(pipeline::Stage::Render, || write_all(run, &file.data))?;
        }
        let runs = &runs[usize::from(going_on.is_some())..];
        // A distinct run ends the hold. Drop its file before admitting more pixels.
        let going_on = going_on.filter(|_| runs.is_empty());
        let run_of = |k: u64| runs.iter().find(|(_, run)| run.first() == Some(&k)).map_or(&[] as &[u64], |(_, run)| run);
        // The bytes of a last run long enough to go on in the next batch.
        let kept = std::sync::OnceLock::new();
        let last_run = runs.last().filter(|(_, run)| run.len() > 1 || seed).and_then(|(key, run)| Some(((*key)?, *run.first()?)));
        let keep = |k: u64, data: std::borrow::Cow<'_, [u8]>| {
            if let Some(store) = &cycle {
                store.keep(run_of(k), data.into_owned());
                return;
            }
            if let Some((key, first)) = last_run
                && first == k
                && let Some(file) = reuse::HeldFile::new(key, data.into_owned(), seed, cx)
            {
                let _ = kept.set(file);
            }
        };
        let ks: Vec<u64> = runs.iter().filter_map(|(_, run)| run.first().copied()).collect();
        let last = ks.last().copied();
        let hit = std::sync::atomic::AtomicBool::new(false);
        // The last frame's pixels and PNG when it missed (`None` inside: too large to keep).
        let staged = std::sync::OnceLock::new();
        let output = StillOutput { format: fmt, channels, size: (w, h), quality: cx.output.quality, png, parallel };
        // Frames of 8-bit pixels that change in part take the rest from the frame before.
        let parts = pixel_channels(output).filter(|_| !streamed && reuse.is_none() && cx.draws_parts(comp, w, h));
        if let Some(c) = &mut census {
            c.representatives.clone_from(&ks);
            // Keep the actual indices after cache hits and carry. Only the offline
            // decoder can tell which unkeyed representatives repeat a picture.
            c.unkeyed = runs.iter().filter(|(key, _)| key.is_none()).filter_map(|(_, run)| run.first().copied()).collect();
            (c.parts, c.slot) = sequence_census_labels(cx, parts.is_some(), streamed, reuse.is_some(), c.proof, cycle.is_some(), matte.is_some());
        }
        let compress = |_: u64, img: Image| {
            check_vector_draw(&cx.vector_failure)?;
            let encode = |img| {
                let mut buf = std::io::Cursor::new(Vec::new());
                write_still(cx, &mut buf, img, comp, output)?;
                Ok(buf.into_inner())
            };
            match &matte {
                // This borrows only encoded bytes. The current render still supplies
                // its own read log to write_all / Stream::put_file, even on a hit.
                Some(slot) => slot.encode(img, &cx.matte_hits, encode),
                None => encode(img).map(std::borrow::Cow::Owned),
            }
        };
        let written: Vec<Result<u64>> = if let Some(channels) = parts {
            let image = |_, img: effectcraft_raster::Image| cx.pixels(&img, comp, channels, w, h);
            let pixels = cx.shared(comp, all.clone(), &pictures, (channels, w, h), (), async |ks| cx.frames(comp, ks, image).await).await;
            // Do not open a file for a failed draw.
            check_vector_draw(&cx.vector_failure)?;
            let firsts = all.par_iter().zip(pixels).filter(|(k, _)| !run_of(**k).is_empty());
            cx.timed(pipeline::Stage::Render, || {
                firsts
                    .map(|(k, px)| {
                        let data = if let Some(slot) = &matte {
                            slot.packed(&px, &cx.matte_hits)?
                        } else {
                            let mut buf = std::io::Cursor::new(Vec::new());
                            write_pixels(cx, &mut buf, &px, output)?;
                            std::borrow::Cow::Owned(buf.into_inner())
                        };
                        let n = write_all(run_of(*k), &data)?;
                        keep(*k, data);
                        Ok(n)
                    })
                    .collect()
            })
        } else if parallel
            && reuse.is_none()
            && let Some(done) = cx.timed(pipeline::Stage::Render, || {
                // Only this ordered drain chooses storage paths. Release each
                // batch before rendering more, keeping the same progress window.
                cx.overlap_stills(comp, &ks, output, compress, |k, file| {
                    check_vector_draw(&cx.vector_failure)?;
                    if cx.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                        return Err(ExportError::Cancelled);
                    }
                    let data = file?;
                    bytes += write_all(run_of(k), &data)?;
                    keep(k, data);
                    Ok(())
                })
            })
        {
            done?;
            Vec::new()
        } else {
            cx.frames(comp, ks, |k, img| {
                // Do not open a file for a failed draw.
                check_vector_draw(&cx.vector_failure)?;
                let path = sequence_path(cx.path, f0 + k as i64);
                if cx.sink.is_some() && cx.options.strict_footage {
                    // Charge parallel encoders as they grow, before holding a complete frame.
                    let mut file = cx.create(&path)?;
                    write_still(cx, &mut file, img, comp, output)?;
                    if let out::Out::Mem { path, cur, .. } = &mut file {
                        *path = cx.place(path, cur.get_ref().len() as u64);
                    }
                    return file.finish();
                }
                if let Some(slot) = &reuse {
                    let rgba = cx.pixels(&img, comp, channels, w, h);
                    let write = |data: &[u8]| write_all(run_of(k), data);
                    if let Some(data) = slot.lookup(&rgba) {
                        let n = write(data)?;
                        if let Some(c) = &census {
                            c.rgba.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        hit.store(true, std::sync::atomic::Ordering::Relaxed);
                        return Ok(n);
                    }
                    let mut data = Vec::new();
                    let encoding = sequence_census::span(cx.png_census, "encode");
                    png.write(&mut data, &rgba, w, h, image::ExtendedColorType::Rgba8)?;
                    drop(encoding);
                    let n = write(&data)?;
                    if Some(k) == last {
                        let fits = reuse::Reuse::<Vec<u8>>::fits(rgba.capacity(), data.capacity());
                        let _ = staged.set(fits.then_some((rgba, data)));
                    }
                    return Ok(n);
                }
                // Encode in memory first: the storage hook decides where it fits.
                let data = compress(k, img)?;
                let n = write_all(run_of(k), &data)?;
                keep(k, data);
                Ok(n)
            })
            .await
        };
        held = if carry.into_inner() {
            kept.into_inner().or(going_on)
        } else {
            pictures = pipeline::Held::new();
            None
        };
        for r in written {
            bytes += r?;
        }
        // A hit on any frame of the batch ends a run of misses, so record it before replacing
        // the stored frame. Only a miss at the last scheduled frame replaces it: otherwise (a
        // hit there, or an entirely skipped batch) it stays.
        if let Some(slot) = &mut reuse
            && hit.into_inner()
        {
            slot.hit();
        }
        if let Some(pair) = staged.into_inner() {
            reuse = reuse.zip(pair).and_then(|(slot, (rgba, data))| {
                let capacity = data.capacity();
                slot.replacement(rgba, data, capacity)
            });
        }
        if let Some(c) = census {
            c.finish(cx, i, end);
        }
        st.advance(end - i)?;
        i = end;
    }
    if let Some(clock) = cx.png_census {
        // Run the shadow proof only after the last write. It cannot
        // supply a key, change a representative or affect Auto's choice.
        let shadow = sequence_census::static_children(cx, comp, st.total);
        sequence_census::emit(format_args!(
            "done clock_ns={} first_number={f0} total={} ns={} width={w} height={h} bits={} channels={channels:?} gpu_attached={} disk_configured={} disk_active={} {shadow}",
            clock.elapsed().as_nanos(),
            st.total,
            st.t0.elapsed().as_nanos(),
            cx.output.output_bits(),
            cx.accel.is_some(),
            cx.options.kept.is_some(),
            stream.is_some()
        ));
    }
    Ok(Report {
        path: sequence_path(cx.path, f0),
        frames: 0,
        width: w,
        height: h,
        seconds: 0.0,
        bytes,
        audio: false,
        log: None,
        overflow: vec![],
        timing: Default::default(),
    })
}

#[derive(Clone, Copy)]
struct StillOutput {
    format: OutputFormat,
    channels: Channels,
    size: (u32, u32),
    quality: u8,
    png: sequence_encode::Png,
    parallel: bool,
}

fn write_still<W: std::io::Write + std::io::Seek>(cx: &Cx, file: &mut W, img: Image, comp: &Comp, output: StillOutput) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), .. } = output;
    match fmt {
        OutputFormat::ExrSequence => {
            // Linear light, premultiplied (the EXR convention); RGB keeps alpha = 1 over the background.
            // Colour is floored at 0 but not capped at 1: a 32 bpc frame's over-range values survive (#339).
            // The frame was rendered without the HDR step (`RenderOpts::skip_hdr_step`) and is
            // decoded with the output space's curve, in the output space's primaries.
            let pipe = effectcraft_render::color::Pipe::of(&cx.project.settings);
            let dec = pipe.output_linear();
            let lin3 = |c: [f32; 3]| dec.apply(c.map(|v| v.max(0.0)));
            let data = sequence_encode::linear_pixels(img, (w, h), output.parallel, |p| {
                let (c, a) = match channels {
                    // Alpha is coverage, not encoded colour: written as it is.
                    Channels::Alpha => ([p[3].clamp(0.0, 1.0); 3], 1.0),
                    Channels::Rgba => {
                        let a = p[3].clamp(0.0, 1.0);
                        let c = if a > 0.0 { lin3([p[0] / a, p[1] / a, p[2] / a]).map(|v| v * a) } else { [0.0; 3] };
                        (c, a)
                    }
                    Channels::Rgb => {
                        // The background is added to the output-encoded frame as it is, as every other output
                        // does (`Image::to_rgba8_over`), then decoded with the frame: same colour as a PNG.
                        let k = 1.0 - p[3].clamp(0.0, 1.0);
                        (lin3([0, 1, 2].map(|i| p[i] + comp.background[i] * k)), 1.0)
                    }
                };
                [c[0], c[1], c[2], a]
            });
            // Scan lines with the module's compression and sample type (`exr_out`), naming the primaries and
            // white the values are in (the output space's), for Nuke, AE and Blender.
            let om = cx.output;
            let chroma = Some(pipe.output_linear_space().exr_chromaticities());
            exr_out::write_rgba(file, data.as_flattened(), (w as usize, h as usize), (om.exr_compression, om.exr_bit_depth), chroma)
                .map_err(|e| ExportError::Encode(e.to_string()))
        }
        _ => {
            let channels = pixel_channels(output).ok_or_else(|| ExportError::Unsupported(format!("{} is not a still format", fmt.label())))?;
            if cx.output.output_bits() == 16 {
                let conversion = sequence_census::span(cx.png_census, "convert");
                let (data, ct) = deep::Source { img: &img, channels, mode: cx.output.alpha_mode, bg: comp.background }.still(w, h);
                drop(conversion);
                return write_samples(cx, file, &data, ct, output);
            }
            // PNG needs only coverage even without frame overlap. The ordinary
            // Pack::Alpha path also uses Rayon but stages [v, v, v, 255] first.
            if (fmt == OutputFormat::PngSequence || (fmt == OutputFormat::TargaSequence && output.parallel))
                && channels == Channels::Alpha
                && (img.width, img.height) == (w, h)
            {
                use rayon::prelude::*;
                let conversion = sequence_census::span(cx.png_census, "convert");
                let matte: Vec<u8> = img.data.par_iter().with_min_len(16 * 1024).map(sequence_matte::coverage8).collect();
                drop(conversion);
                return write_samples(cx, file, &matte, image::ExtendedColorType::L8, output);
            }
            write_pixels(cx, file, &cx.pixels(&img, comp, channels, w, h), output)
        }
    }
}

/// The channels of the 8-bit pixels an image file is written from, `None` for formats that keep
/// finer values.
fn pixel_channels(output: StillOutput) -> Option<Channels> {
    match output.format {
        OutputFormat::JpegSequence if output.channels != Channels::Alpha => Some(Channels::Rgb),
        OutputFormat::JpegSequence | OutputFormat::PngSequence | OutputFormat::TiffSequence | OutputFormat::TargaSequence => Some(output.channels),
        _ => None,
    }
}

/// Write one image file from its pixels ([`pixel_channels`]).
fn write_pixels<W: std::io::Write + std::io::Seek>(cx: &Cx, file: &mut W, px: &[u8], output: StillOutput) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), quality, .. } = output;
    use image::{ExtendedColorType, ImageEncoder};
    match fmt {
        OutputFormat::JpegSequence => {
            let rgb: Vec<u8> = px.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, quality.clamp(1, 100))
                .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
                .map_err(|e| ExportError::Encode(e.to_string()))
        }
        OutputFormat::PngSequence | OutputFormat::TiffSequence | OutputFormat::TargaSequence => {
            let conversion = sequence_census::span(cx.png_census.filter(|_| channels != Channels::Rgba), "convert");
            if fmt == OutputFormat::PngSequence
                && channels == Channels::Rgb
                && let Some(arena) = cx.png_arena.get_or_init(|| png_arena::Arena::configured(cx.options.cache_budget))
            {
                return arena.with_rgb(px, output.parallel, |rgb| {
                    drop(conversion);
                    write_samples(cx, file, rgb, ExtendedColorType::Rgb8, output)
                });
            }
            let (data, ct) = match channels {
                Channels::Rgba => return write_samples(cx, file, px, ExtendedColorType::Rgba8, output),
                Channels::Rgb if output.parallel => {
                    use rayon::prelude::*;
                    let rgb: Vec<[u8; 3]> = px.as_chunks::<4>().0.par_iter().with_min_len(16 * 1024).map(|p| [p[0], p[1], p[2]]).collect();
                    (rgb.into_flattened(), ExtendedColorType::Rgb8)
                }
                Channels::Alpha => (px.as_chunks::<4>().0.iter().map(|p| p[0]).collect(), ExtendedColorType::L8),
                Channels::Rgb => {
                    let mut rgb = vec![0; px.len() / 4 * 3];
                    for (o, p) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(px.as_chunks::<4>().0) {
                        *o = [p[0], p[1], p[2]];
                    }
                    (rgb, ExtendedColorType::Rgb8)
                }
            };
            drop(conversion);
            write_samples(cx, file, &data, ct, output)
        }
        f => Err(ExportError::Unsupported(format!("{} is not a still format", f.label()))),
    }
}

/// Write one image file from samples in the order and depth of `ct`.
fn write_samples<W: std::io::Write + std::io::Seek>(cx: &Cx, file: &mut W, data: &[u8], ct: image::ExtendedColorType, output: StillOutput) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), .. } = output;
    use image::ImageEncoder;
    match fmt {
        OutputFormat::PngSequence => {
            let _span = sequence_census::span(cx.png_census, "encode");
            output.png.write(file, data, w, h, ct)
        }
        // The shared footerless writer: uncompressed, top-left origin, the alpha bits in the
        // image descriptor: 8 for RGB + Alpha, 0 otherwise.
        OutputFormat::TargaSequence => {
            let layout = match channels {
                Channels::Rgba => craft_tga::Layout::Rgba,
                Channels::Alpha => craft_tga::Layout::Gray,
                Channels::Rgb => craft_tga::Layout::Rgb,
            };
            craft_tga::write_top_left_raw(file, w, h, layout, data).map_err(|e| ExportError::Encode(e.to_string()))
        }
        // (the TIFF encoder needs Seek)
        OutputFormat::TiffSequence => image::codecs::tiff::TiffEncoder::new(file).write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string())),
        f => Err(ExportError::Unsupported(format!("{} is not a still format", f.label()))),
    }
}

async fn gif_export(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    use craft_gif::write::{AnimationWriter, Disposal, Options, PreparedFrame};

    validate_gif_dimensions(w, h)?;
    let path = job.place_stream(w, h, st.total, job.settings.rate(comp).as_f64(), false);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(pipeline::Stage::EncodeWrite, || job.create(&path))?;
    let t = Instant::now();
    let enc = AnimationWriter::new(
        &mut file,
        w,
        h,
        Options {
            loop_forever: job.output.gif_loop,
            disposal: if job.output.channels == Channels::Rgba { Disposal::Background } else { Disposal::Keep },
            speed: 10,
        },
    )
    .map_err(|e| ExportError::Encode(e.to_string()));
    job.add_time(pipeline::Stage::EncodeWrite, t);
    let mut enc = enc?;
    let rate = job.settings.rate(comp);
    // GIF delays are in 1/100 s: carry the rounding error so long animations keep their timing.
    let cs_per_frame = 100.0 * rate.den as f64 / rate.num as f64;
    let mut clock = 0.0f64;
    let mut emitted = 0u64;
    let window = admission::admit(job, comp, st.total)?;
    let mut i = 0;
    while i < st.total {
        let end = (i + window.frames).min(st.total);
        let frames: Vec<std::result::Result<PreparedFrame, craft_gif::write::Error>> = job
            .frames(comp, (i..end).collect(), |_, img| craft_gif::write::prepare_frame(w, h, job.pixels_with(&img, comp, job.output.channels, w, h, false), 10))
            .await;
        let t = Instant::now();
        let wrote = frames.into_iter().try_for_each(|frame| {
            clock += cs_per_frame;
            let d = (clock.round() as u64).saturating_sub(emitted).max(1);
            emitted += d;
            let frame = frame.map_err(|e| ExportError::Encode(e.to_string()))?;
            enc.write_prepared_frame(frame, d.min(u16::MAX as u64) as u16).map_err(|e| ExportError::Encode(e.to_string()))
        });
        // The GIF writer compresses as it writes: the two are not measured apart.
        job.add_time(pipeline::Stage::EncodeWrite, t);
        wrote?;
        st.advance(end - i)?;
        i = end;
    }
    let t = Instant::now();
    let finished = enc.finish().map(drop).map_err(|e| ExportError::Encode(e.to_string()));
    job.add_time(pipeline::Stage::EncodeWrite, t);
    finished?;
    let bytes = job.timed(pipeline::Stage::EncodeWrite, || file.finish())?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: false, log: None, overflow: vec![], timing: Default::default() })
}

fn validate_gif_dimensions(w: u32, h: u32) -> Result<()> {
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(ExportError::Unsupported("GIF frames are limited to 65535 px".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_crops_and_pads() {
        let px: Vec<u8> = (0..3 * 3 * 4).map(|v| v as u8).collect();
        let c = fit(px.clone(), 3, 3, 2, 2);
        assert_eq!(c.len(), 16);
        assert_eq!(&c[0..8], &px[0..8]);
        assert_eq!(&c[8..16], &px[12..20]);
        let p = fit(px, 3, 3, 4, 4);
        assert_eq!(p.len(), 64);
        assert_eq!(&p[12..16], &[0, 0, 0, 0]);
        assert_eq!(OutputFormat::H264.coded_size(1, 101), (2, 100));
        assert_eq!(OutputFormat::Gif.coded_size(1, 101), (1, 101));
    }

    #[test]
    fn gif_dimension_limit_keeps_the_existing_unsupported_error() {
        assert!(validate_gif_dimensions(u16::MAX as u32, u16::MAX as u32).is_ok());
        assert!(matches!(
            validate_gif_dimensions(u16::MAX as u32 + 1, 1),
            Err(ExportError::Unsupported(message)) if message == "GIF frames are limited to 65535 px"
        ));
    }
}
