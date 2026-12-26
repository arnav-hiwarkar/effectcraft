//! Render Queue jobs: render a composition's time span and write it through an output module.
//!
//! | Format | Container / files | Video | Alpha | Audio |
//! |---|---|---|---|---|
//! | H.264 | MP4 | `craft_video::h264` High, 8-bit 4:2:0 BT.709 limited, VBR | no | AAC-LC (`craft_audio::aac`), mono/stereo |
//! | ProRes | QuickTime MOV | FilmCraft ProRes 422 Proxy/LT/422/HQ, 10-bit; 4444/4444 XQ 4:4:4 | 4444 (16-bit alpha coding) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | Uncompressed | QuickTime MOV (`raw `) | 8-bit RGB (depth 24, rows padded to even bytes) or ARGB (depth 32) | RGB + Alpha (straight or premultiplied) | PCM 16/24-bit or 32-bit float, mono/stereo |
//! | PNG / JPEG / TIFF sequence | one file per frame | 8-bit | PNG, TIFF | — |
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
//! Frames are rendered in parallel batches (rayon; one batch ≈ one frame per core) and handed to
//! the encoder in order. They share the job's layer cache, as viewer frames share the viewer's:
//! static and transform-only layers render once per job. Progress is reported after each batch through a callback that can cancel
//! the job by returning `false`. Codecs and the MP4/MOV muxer are FilmCraft's pure-Rust crates
//! (plan ADR 0001); nothing outside this crate touches them.
//!
//! H.264 requires even dimensions: odd output sizes are cropped by one pixel (padded when the
//! output is a single pixel wide/high).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod encode;
pub mod exr_out;
mod hevc_av1;
mod jpeg;
mod out;
mod pipeline;
mod reuse;
#[doc(hidden)]
pub use reuse::REUSE_HITS;
mod uncompressed;
mod webm;
mod webm_av1;

use web_time::Instant;

use effectcraft_project::render_queue::{
    AudioOutput, Channels, OutputFormat, OutputModule, RenderLog, RenderQuality, RenderSettings, RenderTiming, sequence_path,
};
use effectcraft_project::{Comp, ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::{ExprHost, FootageSource};

pub use effectcraft_project::render_queue;
pub use effectcraft_project::render_queue::StorageQuota;
pub use out::{Sink, SinkBudget};
pub(crate) use pipeline::Cx;
pub use pipeline::{CACHE_BUDGET, GPU_INFLIGHT_MAX, RENDERER_ENV, auto_gpu_frames, pick_renderer};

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
    /// Stop when neither the continuous vector nor its fallback produced a frame, or a
    /// required movie (footage or proxy) could not be opened or decoded.
    pub strict_footage: bool,
    /// Render Queue stop requests can arrive after the last progress callback,
    /// while a strict export is replacing existing files. HEVC also checks it between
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
    /// Reads the bytes of memory the system can hand out now (`None`: unknown), for Auto's CPU
    /// frames in flight (#1615): read at most once per job, when a job renders on the CPU after
    /// a GPU frame measured a frame's working memory. `None`: CPU frames are capped only by
    /// `EFFECTCRAFT_CPU_INFLIGHT`.
    pub free_memory: Option<&'a (dyn Fn() -> Option<u64> + Sync)>,
    /// What each of the job's own two layer caches (one per compositor) may hold when it has no
    /// Render Queue run's caches (#3941): the session's budget for an export's caches. Both are
    /// in the memory accountant's common budget, so together with the other caches they stay
    /// within it. `None`: [`CACHE_BUDGET`].
    pub cache_budget: Option<usize>,
    /// Most bytes a strict job with a [`Sink`] may hold before its module succeeds, counting
    /// files still being encoded (`None`: no limit). Going past it fails the job with no
    /// media delivery. Diagnostic logs, non-strict jobs and file-system jobs are exempt.
    pub strict_sink_budget: Option<u64>,
    /// Memory the job's [`Sink`] files may grow to, shared with any other job given the same
    /// budget (`None`: no limit). A write past it fails the job and nothing over budget is
    /// delivered. If rendering already failed, a diagnostic that does not fit is omitted
    /// without replacing that error. File-system jobs ignore the budget.
    pub sink_budget: Option<&'a SinkBudget>,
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

/// Progress after a batch of frames.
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
    job.output.format.supports_audio()
        && match job.output.audio {
            AudioOutput::On => true,
            AudioOutput::Off => false,
            AudioOutput::Auto => effectcraft_render::audio::comp_has_audio(job.project, job.comp),
        }
}

/// Run the export (blocking). `progress` is called after every batch; returning `false` cancels.
pub fn export(job: &Job, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    effectcraft_render::passes::block_on(export_async(job, progress))
}

/// [`export`] as a future: with an accelerator whose readbacks are deferred (WebGPU in a
/// browser worker) every frame renders in passes, awaiting the device in between
/// ([`effectcraft_render::passes`]); otherwise it never waits and frames render in parallel
/// batches as in [`export`].
pub async fn export_async(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
    let t0 = Instant::now();
    let cx = Cx::new(job);
    // A job of a Render Queue run leaves the pooled working textures warm for the next one.
    let render = RenderEnd(job.accel.filter(|_| job.options.caches.is_none()));
    // (dropped before `render`: an export that panics leaves none of the files it opened)
    let mut outputs = RemoveOutputs(Some(&cx));
    let mut r = export_with(&cx, progress, t0).await;
    if let Err(error) = check_vector_draw(&cx.vector_failure) {
        // A parent composition or effect may have cached a partial frame.
        if let Some(caches) = &job.options.caches {
            caches.cpu.clear();
            caches.gpu.clear();
        }
        r = r.and(Err(error));
    }
    if r.is_ok()
        && job.options.strict_footage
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
    let timing = r.as_ref().ok().map(|rep| cx.timing(wall, rep.frames));
    if let Some(t) = &timing {
        log::info!(target: "effectcraft_export", "{}: {}", cx.job.options.label, t.summary());
    }
    let log = cx.write_log(&r, wall, timing.as_ref().or(unfinished.as_ref()))?;
    if let Ok(rep) = &mut r {
        rep.timing = timing.unwrap_or_default();
        rep.log = log;
        rep.overflow = cx.overflowed.lock().unwrap_or_else(|e| e.into_inner()).clone();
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

async fn export_with(cx: &Cx<'_>, progress: &mut dyn FnMut(&Progress) -> bool, t0: Instant) -> Result<Report> {
    let comp = cx.comp().ok_or(ExportError::NoComp)?;
    let total = cx.settings.frame_count(comp);
    let mut st = State { t0, total, done: 0, progress, vector_failure: &cx.vector_failure };
    st.advance(0)?;
    let (w, h) = output_size(comp, cx.settings, cx.output);
    let mut report = match cx.output.format {
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::ProRes | OutputFormat::Uncompressed => {
            encode::movie(cx, comp, w, h, &mut st).await?
        }
        OutputFormat::Gif => gif_export(cx, comp, w, h, &mut st).await?,
        OutputFormat::WebM => webm::webm(cx, comp, w, h, &mut st).await?,
        OutputFormat::Wav => webm::audio_file(cx, comp, false, &mut st)?,
        OutputFormat::Aiff => webm::audio_file(cx, comp, true, &mut st)?,
        f if f.is_sequence() => sequence(cx, comp, w, h, &mut st).await?,
        f => return Err(ExportError::Unsupported(f.label().into())),
    };
    report.seconds = t0.elapsed().as_secs_f64();
    report.frames = total;
    (report.width, report.height) = (w, h);
    Ok(report)
}

fn check_vector_draw(failure: &std::sync::OnceLock<String>) -> Result<()> {
    match failure.get() {
        Some(why) => Err(ExportError::Unsupported(why.clone())),
        None => Ok(()),
    }
}

pub(crate) struct State<'p> {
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
        self.done += n;
        let p = self.snapshot();
        if (self.progress)(&p) { Ok(()) } else { Err(ExportError::Cancelled) }
    }
}

/// Frames per parallel batch.
pub(crate) fn batch_size() -> u64 {
    rayon::current_num_threads().clamp(2, 16) as u64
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

async fn sequence(cx: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    use rayon::prelude::*;
    use std::sync::Arc;
    let f0 = first_frame_number(cx, comp);
    let fmt = cx.output.format;
    let channels = match cx.output.channels {
        Channels::Rgba if !fmt.supports_alpha() => Channels::Rgb,
        c => c,
    };
    let jpeg =
        (fmt == OutputFormat::JpegSequence).then(|| jpeg::Encoder::new(w, h, cx.output.quality)).transpose().map_err(|e| ExportError::Encode(e.to_string()))?;
    let output = StillOutput { format: fmt, channels, size: (w, h), jpeg: jpeg.as_ref() };
    let batch = batch_size();
    // All frames in a batch borrow the same previous PNG. Budget a second
    // pair until every write has succeeded and the replacement can take over.
    let mut reuse = reuse::Reuse::<Vec<u8>>::new(cx, w, h, st.total);
    let mut held: Option<(u64, Arc<Vec<u8>>)> = None;
    let pictures = pipeline::Held::new();
    let mut bytes = 0u64;
    let mut i = 0;
    while i < st.total {
        // (finished pictures count towards the frames held at once, too; the compositor is chosen
        // by timing the first frames, which takes all of them)
        let end = (i + cx.choice().and_then(|_| cx.cpu_cap()).map_or(batch, |cap| batch.min(cap.max(1) as u64))).min(st.total);
        let ks: Vec<u64> = (i..end).filter(|k| !(cx.settings.skip_existing && cx.frame_exists(&sequence_path(cx.path, f0 + *k as i64)))).collect();
        let all = ks.clone();
        // Frames that show one picture are one file's bytes, written once per frame. (A strict
        // job into memory writes as it encodes, each file on its own budget.)
        let streamed = cx.sink.is_some() && cx.options.strict_footage;
        let runs = cx.timed(pipeline::Stage::Render, || cx.runs(comp, &ks));
        let write_all = |run: &[u64], data: &[u8]| -> Result<u64> {
            run.iter().map(|k| cx.write_frame(&cx.place(&sequence_path(cx.path, f0 + *k as i64), data.len() as u64), data)).sum()
        };
        let going_on = held.take().filter(|(key, _)| runs.first().is_some_and(|(k, _)| *k == Some(*key)));
        if let (Some((_, data)), Some((_, run))) = (&going_on, runs.first()) {
            bytes += cx.timed(pipeline::Stage::Render, || write_all(run, data))?;
        }
        let runs = &runs[usize::from(going_on.is_some())..];
        if runs.is_empty() {
            // No new picture to draw, hash again or compress.
            held = going_on;
            st.advance(end - i)?;
            i = end;
            continue;
        }
        let run_of = |k: u64| runs.iter().find(|(_, run)| run.first() == Some(&k)).map_or(&[] as &[u64], |(_, run)| run);
        // A strict sink already holds the last file. On disk retain a
        // singleton only if the next batch starts with the same picture.
        let kept = std::sync::OnceLock::new();
        let last_run = runs.last().and_then(|(key, run)| {
            let key = (*key)?;
            if end == st.total || reuse.is_some() || !(streamed || run.len() > 1 || cx.held_key(comp, end) == Some(key)) {
                return None;
            }
            Some((key, *run.first()?))
        });
        let keep = |k: u64, data: Arc<Vec<u8>>| {
            if let Some((key, first)) = last_run
                && first == k
            {
                let _ = kept.set((key, data));
            }
        };
        let ks: Vec<u64> = runs.iter().filter_map(|(_, run)| run.first().copied()).collect();
        let last = ks.last().copied();
        let hit = std::sync::atomic::AtomicBool::new(false);
        // The last frame's pixels and PNG when it missed (`None` inside: too large to keep).
        let staged = std::sync::OnceLock::new();
        // Frames of 8-bit pixels that change in part take the rest from the frame before.
        let parts = pixel_channels(output).filter(|_| !streamed && reuse.is_none() && cx.draws_parts(comp, w, h));
        let written: Vec<Result<u64>> = if let Some(channels) = parts {
            let image = |_, img: effectcraft_raster::Image| cx.pixels(&img, comp, channels, w, h);
            let pixels = cx.shared(comp, all.clone(), &pictures, (channels, w, h), |_, px| px, async |ks| cx.frames(comp, ks, image).await).await;
            // Do not open a file for a failed draw.
            check_vector_draw(&cx.vector_failure)?;
            let firsts = all.par_iter().zip(pixels).filter(|(k, _)| !run_of(**k).is_empty());
            cx.timed(pipeline::Stage::Render, || {
                firsts
                    .map(|(k, px)| {
                        let mut buf = std::io::Cursor::new(Vec::new());
                        write_pixels(&mut buf, &px, output)?;
                        let data = buf.into_inner();
                        let n = write_all(run_of(*k), &data)?;
                        keep(*k, Arc::new(data));
                        Ok(n)
                    })
                    .collect()
            })
        } else {
            cx.still_frames(comp, ks, output, |k, frame| {
                // Do not open a file for a failed draw.
                check_vector_draw(&cx.vector_failure)?;
                let path = sequence_path(cx.path, f0 + k as i64);
                if streamed {
                    // Charge parallel encoders as they grow, before holding a complete frame.
                    let mut file = cx.create(&path)?;
                    write_still(cx, &mut file, frame, comp, output)?;
                    let mut bytes = 0;
                    if let out::Out::Mem { path, cur, .. } = &mut file {
                        *path = cx.place(path, cur.get_ref().len() as u64);
                    }
                    let n = file.finish_with(|data| {
                        // Every repeat still passes through its own budgeted
                        // writer. A refusal aborts before any sink callback.
                        if let Some((_, rest)) = run_of(k).split_first() {
                            bytes = write_all(rest, &data)?;
                        }
                        keep(k, data);
                        Ok(())
                    })?;
                    return Ok(n + bytes);
                }
                if let (Some(slot), StillFrame::Packed(rgba)) = (&reuse, &frame) {
                    let write = |data: &[u8]| write_all(run_of(k), data);
                    if let Some(data) = slot.lookup(rgba) {
                        let n = write(data)?;
                        hit.store(true, std::sync::atomic::Ordering::Relaxed);
                        return Ok(n);
                    }
                    let mut data = Vec::new();
                    write_png(&mut data, rgba, w, h, image::ExtendedColorType::Rgba8)?;
                    let n = write(&data)?;
                    if Some(k) == last {
                        let fits = reuse::Reuse::<Vec<u8>>::fits(rgba.capacity(), data.capacity());
                        if let StillFrame::Packed(rgba) = frame {
                            let _ = staged.set(fits.then_some((rgba, data)));
                        }
                    }
                    return Ok(n);
                }
                // Encode in memory first: the storage hook decides where it fits.
                let mut buf = std::io::Cursor::new(Vec::new());
                write_still(cx, &mut buf, frame, comp, output)?;
                let data = buf.into_inner();
                let n = write_all(run_of(k), &data)?;
                keep(k, Arc::new(data));
                Ok(n)
            })
            .await
        };
        held = kept.into_inner();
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
        st.advance(end - i)?;
        i = end;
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
struct StillOutput<'a> {
    format: OutputFormat,
    channels: Channels,
    size: (u32, u32),
    jpeg: Option<&'a jpeg::Encoder>,
}

/// Flat art often has long runs of equal pixels or rows. Avoid scoring
/// several filters on every scan line when a sample already predicts
/// mostly zero residuals. Only compression depends on this decision.
fn png_filter(data: &[u8], w: usize, h: usize, pixel: usize) -> image::codecs::png::FilterType {
    use image::codecs::png::FilterType;
    if w < 2 || h < 2 || data.len() < 128 * 1024 {
        return FilterType::Adaptive;
    }
    let stride = w * pixel;
    let (mut up, mut left, mut samples) = (0, 0, 0);
    for y in (1..h).step_by(h.div_ceil(32)) {
        for x in (1..w).step_by(w.div_ceil(64)) {
            let i = y * stride + x * pixel;
            let p = &data[i..i + pixel];
            up += usize::from(p == &data[i - stride..i - stride + pixel]);
            left += usize::from(p == &data[i - pixel..i]);
            samples += 1;
        }
    }
    if up.max(left) * 8 < samples * 7 {
        FilterType::Adaptive
    } else if up >= left {
        FilterType::Up
    } else {
        FilterType::Sub
    }
}

fn write_png(file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: image::ExtendedColorType) -> Result<()> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, PngEncoder};
    let pixel = usize::from(ct.bits_per_pixel()) / 8;
    if (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(pixel)) != Some(data.len()) {
        return Err(ExportError::Encode("invalid PNG dimensions".into()));
    }
    let filter = png_filter(data, w as usize, h as usize, pixel);
    PngEncoder::new_with_quality(file, CompressionType::Fast, filter).write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string()))
}

enum StillFrame {
    Packed(Vec<u8>),
    Float(Image),
}

fn write_still<W: std::io::Write + std::io::Seek>(cx: &Cx, file: &mut W, frame: StillFrame, comp: &Comp, output: StillOutput<'_>) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), .. } = output;
    match frame {
        StillFrame::Float(img) if fmt == OutputFormat::ExrSequence => {
            // Linear light, premultiplied (the EXR convention); RGB keeps alpha = 1 over the background.
            // Colour is floored at 0 but not capped at 1: a 32 bpc frame's over-range values survive (#339).
            // The frame was rendered without the HDR step (`RenderOpts::skip_hdr_step`) and is
            // decoded with the output space's curve, in the output space's primaries.
            let pipe = effectcraft_render::color::Pipe::of(&cx.project.settings);
            let img = exr_pixels(img, (w, h), channels, comp.background, &pipe);
            // Scan lines with the module's compression and sample type (`exr_out`), naming the primaries and
            // white the values are in (the output space's), for Nuke, AE and Blender.
            let om = cx.output;
            let chroma = Some(pipe.output_linear_space().exr_chromaticities());
            exr_out::write_rgba(file, img.data.as_flattened(), (w as usize, h as usize), (om.exr_compression, om.exr_bit_depth), chroma)
                .map_err(|e| ExportError::Encode(e.to_string()))
        }
        StillFrame::Packed(px) => write_pixels(file, &px, output),
        StillFrame::Float(_) => Err(ExportError::Unsupported(format!("{} is not a still format", fmt.label()))),
    }
}

/// A 4K float canvas is about 127 MiB. Convert it in place on the row
/// workers before the scan-line encoder starts compressing its blocks.
fn exr_pixels(mut img: Image, size: (u32, u32), channels: Channels, background: [f32; 3], pipe: &effectcraft_render::color::Pipe) -> Image {
    use rayon::prelude::*;
    if (img.width, img.height) != size {
        img = img.crop(0, 0, size.0, size.1);
    }
    let dec = pipe.output_linear();
    let lin3 = |c: [f32; 3]| dec.apply(c.map(|v| v.max(0.0)));
    img.rows_mut().for_each(|(_, row)| {
        for p in row {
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
                    (lin3([0, 1, 2].map(|i| p[i] + background[i] * k)), 1.0)
                }
            };
            *p = [c[0], c[1], c[2], a];
        }
    });
    img
}

/// The channels of the 8-bit pixels an image file is written from, `None` for formats that keep
/// finer values.
fn pixel_channels(output: StillOutput<'_>) -> Option<Channels> {
    match output.format {
        OutputFormat::JpegSequence if output.channels != Channels::Alpha => Some(Channels::Rgb),
        OutputFormat::JpegSequence | OutputFormat::PngSequence | OutputFormat::TiffSequence | OutputFormat::TargaSequence => Some(output.channels),
        _ => None,
    }
}

fn still_channels<const N: usize>(px: &[u8], select: impl Fn([u8; 4]) -> [u8; N] + Sync) -> Vec<u8> {
    use rayon::prelude::*;
    let src = px.as_chunks::<4>().0;
    let mut data = vec![0; src.len() * N];
    data.as_chunks_mut::<N>().0.par_chunks_mut(16384).zip(src.par_chunks(16384)).for_each(|(dst, src)| {
        for (out, pixel) in dst.iter_mut().zip(src) {
            *out = select(*pixel);
        }
    });
    data
}

/// Write one image file from its pixels ([`pixel_channels`]).
fn write_pixels<W: std::io::Write + std::io::Seek>(file: &mut W, px: &[u8], output: StillOutput<'_>) -> Result<()> {
    let StillOutput { format: fmt, channels, size: (w, h), jpeg } = output;
    use image::{ExtendedColorType, ImageEncoder};
    match fmt {
        OutputFormat::JpegSequence => {
            jpeg.ok_or_else(|| ExportError::Encode("missing JPEG tables".into()))?.write(file, px).map_err(|e| ExportError::Encode(e.to_string()))
        }
        OutputFormat::PngSequence | OutputFormat::TiffSequence | OutputFormat::TargaSequence => {
            // A held or partially redrawn frame is shared with the next one. Borrow
            // its RGBA, or write just the requested channels in independent bands.
            let compact;
            let (data, ct) = match channels {
                Channels::Rgba => (px, ExtendedColorType::Rgba8),
                Channels::Alpha => {
                    compact = still_channels(px, |p| [p[0]]);
                    (compact.as_slice(), ExtendedColorType::L8)
                }
                Channels::Rgb => {
                    compact = still_channels(px, |p| [p[0], p[1], p[2]]);
                    (compact.as_slice(), ExtendedColorType::Rgb8)
                }
            };
            match fmt {
                OutputFormat::PngSequence => return write_png(file, data, w, h, ct),
                // The shared footerless writer: uncompressed, top-left origin, the alpha bits in the
                // image descriptor: 8 for RGB + Alpha, 0 otherwise.
                OutputFormat::TargaSequence => {
                    let layout = match channels {
                        Channels::Rgba => craft_tga::Layout::Rgba,
                        Channels::Alpha => craft_tga::Layout::Gray,
                        Channels::Rgb => craft_tga::Layout::Rgb,
                    };
                    return craft_tga::write_top_left_raw(file, w, h, layout, data).map_err(|e| ExportError::Encode(e.to_string()));
                }
                // (the TIFF encoder needs Seek)
                _ => image::codecs::tiff::TiffEncoder::new(file).write_image(data, w, h, ct),
            }
            .map_err(|e| ExportError::Encode(e.to_string()))
        }
        f => Err(ExportError::Unsupported(format!("{} is not a still format", f.label()))),
    }
}

async fn gif_export(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    use craft_gif::write::{AnimationWriter, Disposal, Options, PreparedFrame};

    validate_gif_dimensions(w, h)?;
    let path = job.place(job.path, 1);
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
    let batch = batch_size();
    let mut i = 0;
    while i < st.total {
        let end = (i + batch).min(st.total);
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
    fn strict_stills_match_individual_files_across_holds_and_a_cut() {
        use effectcraft_color::Label;
        use effectcraft_project::{ItemKind, LayerSource, Solid, build};
        use effectcraft_time::{FrameRate, Tick};
        use std::sync::{Arc, Mutex};

        let mut p = Project::default();
        let mut comp = Comp::new(43, 31, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [0.8, 0.2, 0.1], width: 13, height: 9, pixel_aspect: 1.0 };
        let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item }, (13, 9), None);
        layer.in_point = comp.frame_rate.tick_of(5);
        comp.layers.push(layer);
        let cid = p.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        let render = |strict_footage| {
            let files = Arc::new(Mutex::new(Vec::new()));
            let saved = files.clone();
            let sink = move |name: &str, data: Vec<u8>| saved.lock().unwrap().push((name.to_owned(), data));
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp: cid,
                settings: &RenderSettings { time_span: render_queue::TimeSpan::LengthOfComp, ..Default::default() },
                output: &OutputModule::for_format(OutputFormat::JpegSequence),
                path: "frame_[#####].jpg",
                sink: Some(&sink),
                nested_switches: true,
                options: JobOptions { strict_footage, ..Default::default() },
            };
            let report = export(&job, &mut |_| true).unwrap();
            let mut files = std::mem::take(&mut *files.lock().unwrap());
            files.sort_unstable();
            assert_eq!(files.len() as u64, report.frames);
            assert_eq!(files.iter().map(|(_, bytes)| bytes.len() as u64).sum::<u64>(), report.bytes);
            files
        };
        let held = render(true);
        assert!(held[4].1 != held[5].1);
        assert!(held == render(false));
    }

    #[test]
    fn exr_preparation_keeps_highlights_and_pads_before_flattening() {
        let settings = effectcraft_project::ProjectSettings::default();
        let pipe = effectcraft_render::color::Pipe::of(&settings);
        let bg = [0.2, 0.4, 0.6];
        let img = Image::filled(13, 7, [1.5, 0.0, 0.0, 0.5]);
        let rgb = exr_pixels(img.clone(), (14, 8), Channels::Rgb, bg, &pipe);
        assert_eq!(&rgb.get(13, 7)[..3], &pipe.output_linear().apply(bg));
        let matte = exr_pixels(img.clone(), (12, 8), Channels::Alpha, bg, &pipe);
        assert_eq!(matte.get(11, 6), [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(matte.get(11, 7), [0.0, 0.0, 0.0, 1.0]);
        let storage = img.data.as_ptr();
        let rgba = exr_pixels(img, (13, 7), Channels::Rgba, bg, &pipe);
        assert_eq!(storage, rgba.data.as_ptr());
        assert!(rgba.data.iter().all(|p| p[0] > 1.0 && p[3] == 0.5));
    }

    #[test]
    fn repeated_rows_and_columns_remain_lossless_when_the_sample_misses_detail() {
        let (w, h) = (511u32, 257u32);
        assert!(write_png(Vec::new(), &[0; 4], w, h, image::ExtendedColorType::Rgba8).is_err());
        for vertical in [true, false] {
            let mut data: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let v = if vertical { i % w } else { i / w };
                    [v as u8, (v / 3) as u8, (v * 5) as u8, (v * 7) as u8]
                })
                .collect();
            for (i, v) in data.iter_mut().enumerate().step_by(997) {
                *v = i as u8;
            }
            let mut png = vec![];
            write_png(&mut png, &data, w, h, image::ExtendedColorType::Rgba8).unwrap();
            let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
            assert_eq!(decoded.dimensions(), (w, h));
            assert!(decoded.as_raw() == &data);
        }
    }

    #[test]
    fn png_writes_the_selected_channels_across_band_boundaries() {
        let (w, h) = (257, 131);
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, (i / w) as u8, (i / 7) as u8, (i / 13) as u8]).collect();
        for (channels, n) in [(Channels::Rgb, 3), (Channels::Rgba, 4), (Channels::Alpha, 1)] {
            let mut file = std::io::Cursor::new(Vec::new());
            let output = StillOutput { format: OutputFormat::PngSequence, channels, size: (w, h), jpeg: None };
            write_pixels(&mut file, &pixels, output).unwrap();
            let decoded = image::load_from_memory(file.get_ref()).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (w, h));
            assert_eq!(decoded.color().bits_per_pixel(), (8 * n) as u16);
            assert!(decoded.as_bytes().iter().eq(pixels.chunks_exact(4).flat_map(|p| &p[..n])));
        }
    }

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
