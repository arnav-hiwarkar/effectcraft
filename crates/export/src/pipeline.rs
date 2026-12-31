//! The frame pipeline shared by every output format: Render Settings overrides (effects, solo,
//! guide layers, frame blending, motion blur), field rendering with 3:2 pulldown, colour depth,
//! the Output Module's crop and resize, alpha handling, storage overflow and the render log.

mod aperture;
mod cards;
mod crop_window;
mod held_interval;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod hevc_rows;
mod limited;
mod master;
mod parity;
pub(crate) mod period;
#[cfg(test)]
mod region;
mod tiles;

use std::sync::{Arc, Mutex};

use effectcraft_project::render_queue::{
    AlphaMode, Channels, CurrentOrOff, EffectsMode, FieldRender, FrameSample, GroupMiss, GroupRepeats, OutputFormat, OutputModule, PacketReplay, RenderLog,
    RenderTiming, ReplayMiss, ResizeQuality, SwitchOverride, log_path,
};
use effectcraft_project::{BitDepth, Comp, Project};
use effectcraft_raster::yuv::surface::Format as SurfaceFormat;
use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};
use effectcraft_raster::{Image, Pack};
use effectcraft_render::cache::{Damage, DrawnRects, EffectPlan};
use effectcraft_render::color::PxRect;
use effectcraft_render::disk_cache::{PreviewCache, PreviewFrame};
use effectcraft_render::reads::{ReadFiles, ReadLog};
use effectcraft_render::{Backend, Conversion420, FrameMemory, LayerCache, MovieBytes, MoviePack, Pending420, RenderOpts, Renderer, SurfaceResize};
use effectcraft_time::Tick;
use web_time::Instant;

use crate::encode::{Input, Pixels};
use crate::{Job, RenderQuality, out};

/// GPU frames rendered at once until a frame has measured the device memory, and whenever it
/// can't be measured (#898, #879: measured on the #879 project at 1080p on an 8 GB card, 6.3 GB
/// peak with one frame, 7.0 to 7.8 GB with two, the whole card with three).
pub(crate) const GPU_INFLIGHT_DEFAULT: usize = 1;
/// The most GPU frames Auto renders at once (#3335: four and more measured no faster).
pub const GPU_INFLIGHT_MAX: usize = 3;
/// Stop recording ahead on slow frames. A mid-frame readback can still have to
/// drain earlier submissions before it gets its own deadline.
const AHEAD_MAX_FRAME: std::time::Duration = std::time::Duration::from_secs(2);
/// Overrides Settings ▸ Memory & CPU ▸ GPU Frames Rendered at Once: a whole number of frames,
/// at least 1.
pub(crate) const GPU_INFLIGHT_ENV: &str = "EFFECTCRAFT_GPU_INFLIGHT";

/// GPU frames in flight from the `EFFECTCRAFT_GPU_INFLIGHT` value: a positive whole number, or
/// `None` (with a warning when a value was given) when it is unset, 0, negative, not a number
/// or too large.
pub(crate) fn gpu_inflight_env(var: Option<&str>) -> Option<usize> {
    let v = var?;
    match v.trim().parse::<usize>() {
        Ok(n) if n >= 1 => Some(n),
        _ => {
            log::warn!(target: "effectcraft_export", "{GPU_INFLIGHT_ENV}={v:?} is not a whole number of frames of at least 1: ignored");
            None
        }
    }
}

/// Auto's GPU frames in flight from the device memory after a frame (#3335): as many more
/// frames as the budget has room for beyond the allocator's peak (which holds one frame's
/// working memory) and what the caches may still grow by, 1 to [`GPU_INFLIGHT_MAX`]. Unknown
/// memory: 1.
pub fn auto_gpu_frames(m: Option<effectcraft_render::FrameMemory>) -> usize {
    let Some(m) = m.filter(|m| m.budget > 0 && m.frame > 0 && m.peak > 0) else { return GPU_INFLIGHT_DEFAULT };
    let more = m.budget.saturating_sub(m.peak).saturating_sub(m.reserve) / m.frame;
    usize::try_from(more.saturating_add(1)).unwrap_or(GPU_INFLIGHT_MAX).clamp(1, GPU_INFLIGHT_MAX)
}

/// The GPU frames a job renders at once and why (for the render log): the environment's
/// override, else the setting (`pref`, `None` = Auto), else Auto from `measured` (`None`: no
/// GPU frame has rendered yet, so nothing is settled).
pub(crate) fn resolve_gpu_frames(env: Option<&str>, pref: Option<usize>, measured: Option<Option<effectcraft_render::FrameMemory>>) -> Option<(usize, String)> {
    if let Some(n) = gpu_inflight_env(env) {
        return Some((n, format!("set by {GPU_INFLIGHT_ENV}")));
    }
    if let Some(n) = pref.filter(|n| *n >= 1) {
        return Some((n, "Settings".into()));
    }
    let m = measured?;
    let n = auto_gpu_frames(m);
    let mib = |b: u64| b >> 20;
    Some((
        n,
        match m {
            Some(m) => format!(
                "Auto: {} MiB per frame, {} MiB peak and {} MiB cache reserve in a {} MiB budget",
                mib(m.frame),
                mib(m.peak),
                mib(m.reserve),
                mib(m.budget)
            ),
            None => "Auto: the GPU's memory is not known".into(),
        },
    ))
}

/// Overrides the Render Queue's measured choice of compositor for GPU projects with an
/// accelerator (#3335): `gpu` (no measurement, the GPU), `cpu` (Software Rendering) or
/// `auto` (measure, the default).
pub const RENDERER_ENV: &str = "EFFECTCRAFT_RQ_RENDERER";

fn movie_transfers(start: effectcraft_render::MovieTraffic, end: effectcraft_render::MovieTraffic) -> Option<String> {
    let t = end.since(start)?;
    if t == effectcraft_render::MovieTraffic::default() {
        return None;
    }
    Some(format!(
        ", GPU context including trials and concurrent work, float downloads {} B, packed dispatches {}, held {} px, staged {} B, \
         {} map requests spanning {} B, view waits {} ns, host copies {} B in {} ns, mapped leases {} B, same-device surfaces {}",
        t.float_bytes,
        t.packed_dispatches,
        t.held_pixels,
        t.staging_bytes,
        t.map_requests,
        t.map_bytes,
        t.view_wait_ns,
        t.host_copy_bytes,
        t.host_copy_ns,
        t.leased_bytes,
        t.device_surfaces
    ))
}

/// Frames the GPU renders, timed, when a job measures which compositor is faster (after one
/// untimed warm-up frame each: layer cache misses, uploads, kernel builds).
const PROBE_FRAMES: usize = 2;
/// Frames the CPU renders at once, timed, in that measurement: its throughput comes from
/// rendering several frames in parallel, which two frames understate.
const PROBE_CPU_FRAMES: usize = 8;
/// Short jobs skip throughput timing. Packed movie paths can still compare
/// their first picture when the batch has space for two outputs.
const PROBE_MIN_JOB: u64 = 12;
/// Limit the cost of proving a static movie before the first Auto batch.
const HOLD_PROBE_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

/// Only like-for-like encoder inputs can request a parity comparison.
struct Agreement<'a, I> {
    matches: &'a dyn Fn(&I, &I) -> bool,
    packed: &'a dyn Fn(&I) -> Option<&Pixels>,
}

impl<I> Agreement<'_, I> {
    fn sequential(&self, draw: impl Fn(crate::JobRenderer) -> I) -> bool {
        let keys = Default::default();
        let mark = |on| {
            let picture = draw(on);
            parity::signature((self.packed)(&picture)?, &keys)
        };
        let Some(gpu) = mark(crate::JobRenderer::Gpu) else { return false };
        mark(crate::JobRenderer::Cpu) == Some(gpu)
    }
}

/// A two-picture window cannot keep both complete trials. Compare one
/// pair at a time, including motion after a static opening. Charge only
/// drawing time, never the comparison, to each compositor.
fn paired_probe<I>(first: u64, timed: &[u64], render: impl Fn(u64, crate::JobRenderer) -> I, compare: &dyn Fn(&I, &I) -> bool) -> Option<(f64, f64)> {
    let mut gpu_ms = 0.0;
    let mut cpu_ms = 0.0;
    for k in std::iter::once(first).chain(timed.iter().copied()) {
        let start = Instant::now();
        let gpu = render(k, crate::JobRenderer::Gpu);
        let gpu_elapsed = start.elapsed();
        let start = Instant::now();
        let cpu = render(k, crate::JobRenderer::Cpu);
        let cpu_elapsed = start.elapsed();
        if !compare(&gpu, &cpu) {
            return None;
        }
        if k != first {
            gpu_ms += gpu_elapsed.as_secs_f64() * 1e3;
            cpu_ms += cpu_elapsed.as_secs_f64() * 1e3;
        }
    }
    let count = timed.len().max(1) as f64;
    Some((gpu_ms / count, cpu_ms / count))
}

/// Bytes each of a job's own two layer caches (one per compositor) may hold when the caller
/// gives no budget ([`crate::JobOptions::cache_budget`]): together what the job's single cache
/// held before (`LayerCache::default()`).
pub const CACHE_BUDGET: usize = 1 << 29;

/// The faster compositor from measured milliseconds per frame (`None`: not measured, or the
/// GPU stopped). As the viewer's Auto ([`effectcraft_render::AutoPick::MARGIN`]), the CPU wins
/// only when clearly faster: ties and noise stay on the GPU.
pub fn pick_renderer(gpu_ms: Option<f64>, cpu_ms: Option<f64>) -> crate::JobRenderer {
    match (gpu_ms, cpu_ms) {
        (Some(g), Some(c)) if g.is_finite() && c.is_finite() && c < g * effectcraft_render::AutoPick::MARGIN => crate::JobRenderer::Cpu,
        (None, Some(_)) => crate::JobRenderer::Cpu,
        _ => crate::JobRenderer::Gpu,
    }
}

/// How a job's compositor was chosen, for the render log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Choice {
    pub renderer: crate::JobRenderer,
    /// Measured ms per frame on each (`None`: not measured).
    pub gpu_ms: Option<f64>,
    pub cpu_ms: Option<f64>,
    pub why: &'static str,
}

/// Caps CPU frames in flight (#1615): a whole number of frames, at least 1. Within a batch,
/// CPU renders can otherwise keep one frame per thread in flight. Heavy effects can need
/// gigabytes per frame beyond the full-frame buffers estimated at batch admission.
pub(crate) const CPU_INFLIGHT_ENV: &str = "EFFECTCRAFT_CPU_INFLIGHT";

/// CPU frames in flight from the `EFFECTCRAFT_CPU_INFLIGHT` value: `None` (no cap) when unset or
/// blank, a positive whole number, or `None` with a warning when it is 0, negative, not a
/// number or too large.
pub(crate) fn cpu_inflight(var: Option<&str>) -> Option<usize> {
    let v = var?;
    if v.trim().is_empty() {
        return None;
    }
    match v.trim().parse::<usize>() {
        Ok(n) if n >= 1 => Some(n),
        _ => {
            log::warn!(target: "effectcraft_export", "{CPU_INFLIGHT_ENV}={v:?} is not a whole number of frames of at least 1: CPU frames are not capped");
            None
        }
    }
}

/// Auto's CPU frames in flight (#1615): as many frames as half of the `free` bytes the system
/// can hand out hold at `frame` bytes each, 1 to `threads`. `frame` is a GPU frame's measured
/// working memory: both compositors keep 16-byte RGBA pixels (`[f32; 4]`, `Rgba32Float`), and
/// the other half is headroom for the layer caches, decoded footage, the encoder and the
/// estimate being low. `None` (not capped) when either is unknown or `frame` is 0.
pub(crate) fn auto_cpu_frames(frame: Option<u64>, free: Option<u64>, threads: usize) -> Option<usize> {
    let (frame, free) = (frame.filter(|&f| f > 0)?, free?);
    let n = free / 2 / frame;
    Some(usize::try_from(n).unwrap_or(usize::MAX).clamp(1, threads.max(1)))
}

/// The frames-in-flight caps of a batch: `gpu` (#879) for the GPU's memory, `cpu` (#1615) for
/// the process's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inflight {
    pub gpu: Option<usize>,
    pub cpu: Option<usize>,
}

impl Inflight {
    /// Frames rendered at once: the smaller cap while the GPU renders, and only the CPU cap once
    /// it has stopped for good (the CPU fallback renders in parallel, #1511). `None`: uncapped.
    pub fn renders(&self, gpu_live: bool) -> Option<usize> {
        let gpu = self.gpu.filter(|_| gpu_live);
        let n = match (gpu, self.cpu) {
            (Some(g), Some(c)) => Some(g.min(c)),
            (g, c) => g.or(c),
        };
        n.map(|n| n.max(1))
    }

    /// Frames per window, rendered (`renders` at a time) and then encoded in parallel: with a CPU
    /// cap at most that many, so finished images held before encoding count against it too;
    /// with a GPU cap alone, one per thread (the images are in RAM, not VRAM).
    pub fn window(&self, renders: usize) -> usize {
        self.cpu.map_or(renders.max(rayon::current_num_threads()), |c| c.max(1))
    }
}

/// `render` then `encode` over the frames `ks`, results in `ks` order.
///
/// Without `cap` every frame renders and encodes in one parallel batch (the CPU path, as
/// before). With `cap` (GPU frames in flight), the frames go in windows of
/// `max(cap, threads)`: each window renders in consecutive chunks of `cap` (at most `cap`
/// renders at once), then encodes in parallel, so only the render is serialised and at most
/// one window of rendered images is held in memory. Chunks hold no lock or slot, so a failing
/// or panicking frame cannot leak one, and nested parallelism (or a single thread) cannot
/// deadlock.
#[cfg(test)]
pub(crate) fn map_frames<I: Send, T: Send>(
    ks: Vec<u64>,
    cap: Option<usize>,
    render: impl Fn(u64) -> I + Sync + Send,
    encode: impl Fn(u64, I) -> T + Sync + Send,
) -> Vec<T> {
    map_frames_while(ks, Inflight { gpu: cap, cpu: None }, || true, render, encode)
}

/// [`map_frames`] with the caps of `caps`, the GPU cap holding only while `gpu_live()`: once it
/// turns false (the GPU stopped for good, so every frame falls back to the CPU), the remaining
/// frames render under the CPU cap alone, in parallel when there is none, instead of one chunk
/// of the GPU cap at a time. A CPU cap also bounds each window ([`Inflight::window`]).
pub(crate) fn map_frames_while<I: Send, T: Send>(
    ks: Vec<u64>,
    caps: Inflight,
    gpu_live: impl Fn() -> bool,
    render: impl Fn(u64) -> I + Sync + Send,
    encode: impl Fn(u64, I) -> T + Sync + Send,
) -> Vec<T> {
    use rayon::prelude::*;
    if caps.renders(gpu_live()).is_none() {
        return ks.into_par_iter().map(|k| encode(k, render(k))).collect();
    }
    let mut out = Vec::with_capacity(ks.len());
    let mut rest = &ks[..];
    while !rest.is_empty() {
        let Some(n) = caps.renders(gpu_live()) else {
            out.par_extend(rest.par_iter().map(|&k| encode(k, render(k))));
            break;
        };
        let (win, tail) = rest.split_at(caps.window(n).min(rest.len()));
        let mut imgs = Vec::with_capacity(win.len());
        let mut i = 0;
        while i < win.len() {
            let end = caps.renders(gpu_live()).map_or(win.len(), |n| (i + n).min(win.len()));
            imgs.par_extend(win[i..end].par_iter().map(|&k| render(k)));
            i = end;
        }
        out.par_extend(win.par_iter().copied().zip(imgs.into_par_iter()).map(|(k, img)| encode(k, img)));
        rest = tail;
    }
    out
}

/// A panicking encoder fails the export without taking down the render thread.
pub(crate) fn catch_encode<T>(encode: impl FnOnce() -> T) -> crate::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(encode)).map_err(|panic| {
        let why = panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
        crate::ExportError::Encode(format!("the encoder stopped unexpectedly: {why}"))
    })
}

/// Separate pools keep encoding from queuing behind the next render batch.
/// With one core or when threads cannot start, the stages take turns.
pub(crate) struct Beside(Option<MoviePools>);

struct MoviePools {
    render: rayon::ThreadPool,
    encode: rayon::ThreadPool,
}

/// The global Rayon pool's thread count, read from a thread outside every pool:
/// `rayon::current_num_threads()` answers for the caller's pool, and the shared pools outlive
/// whichever export built them. Falls back to the current pool when the probe thread cannot start.
fn global_pool_threads() -> usize {
    std::thread::Builder::new()
        .name("export-pool-probe".into())
        .spawn(rayon::current_num_threads)
        .ok()
        .and_then(|probe| probe.join().ok())
        .unwrap_or_else(rayon::current_num_threads)
}

/// Stack size of an export render thread. A frame whose expressions look up compositions by name
/// needs a little over rayon's 2 MiB default in a debug build, which aborted the process (#4982).
/// The render queue's worker and the preview pools have the same 8 MiB; a batch of one frame runs
/// on the pool thread that installed it, where the render queue's thread used to render it.
const RENDER_STACK: usize = 8 << 20;

/// The builder of the pool that renders movie frames: `threads` threads, each with [`RENDER_STACK`].
fn render_pool_builder(threads: usize) -> rayon::ThreadPoolBuilder {
    rayon::ThreadPoolBuilder::new().num_threads(threads).stack_size(RENDER_STACK).thread_name(|i| format!("export-render-{i}"))
}

fn movie_threads(cores: usize) -> Option<(usize, usize)> {
    let encode = cores / 2;
    (encode > 0).then_some((cores - encode, encode))
}

impl Beside {
    pub const SERIAL: Self = Self(None);

    fn new() -> Beside {
        let cores = std::thread::available_parallelism().map_or(1, usize::from).min(global_pool_threads());
        let pools = movie_threads(cores).and_then(|(render, encode)| {
            let render = render_pool_builder(render).build().ok()?;
            let encode = rayon::ThreadPoolBuilder::new().num_threads(encode).thread_name(|i| format!("export-encode-{i}")).build().ok()?;
            Some(MoviePools { render, encode })
        });
        Beside(pools)
    }

    pub fn render_pool(&self) -> Option<&rayon::ThreadPool> {
        self.0.as_ref().map(|p| &p.render)
    }

    pub fn encoder_threads(&self) -> Option<usize> {
        self.0.as_ref().map(|p| p.encode.current_num_threads())
    }

    /// The process's encode threads, started by the first movie export and shared by all.
    pub fn shared() -> &'static Beside {
        static SHARED: std::sync::OnceLock<Beside> = std::sync::OnceLock::new();
        SHARED.get_or_init(Beside::new)
    }
}

/// The last picture a frame loop made, for the frames after it: a held pose needs no new one, and
/// a frame that differs only in a part is that one with the part drawn anew.
pub(crate) struct Held<T: Picture> {
    last: Mutex<Option<Last<T>>>,
    rects: std::sync::OnceLock<(u64, DrawnRects)>,
    looks: Mutex<Looks>,
    certify: bool,
}

/// Batches looked at for frames that change in part. After some in which none did, only now and
/// then: a comp that moves all over goes on doing so.
#[derive(Default)]
struct Looks {
    in_vain: u32,
    skip: u32,
}

impl Looks {
    fn due(&mut self) -> bool {
        let due = self.skip == 0;
        self.skip = self.skip.saturating_sub(1);
        due
    }

    fn found(&mut self, any: bool) {
        self.in_vain = if any { 0 } else { self.in_vain + 1 };
        self.skip = if self.in_vain > 2 { (1 << (self.in_vain - 2).min(4)) - 1 } else { 0 };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Proof {
    Whole(u64),
    Tiles(u64, tiles::Mode),
}

struct Last<T: Picture> {
    // A pose key describes the drawing, not its packed representation.
    // Check this even for ordinary partial redraws without a certificate.
    layout: (u64, Channels, u32, u32, T::Packing),
    frame: u64,
    /// Ordinary keys and partial redraws never grant either kind of proof.
    proof: Option<Proof>,
    /// [`Cx::held_key`]
    key: Option<u64>,
    picture: Arc<T>,
    /// What it was drawn from, for a job that keeps what it encodes.
    files: Option<ReadFiles>,
}

/// One completed CPU picture, owned by this export, across sparse GOP passes.
/// The index only selects a reference. Every lookup compares both poses again.
struct GopHold {
    index: u64,
    to: Yuv420,
    picture: Arc<Frame420>,
    /// What it was drawn from, for a job that keeps what it encodes.
    files: Option<ReadFiles>,
    _reservation: Arc<dyn effectcraft_render::memory::MemoryHolder>,
}

impl GopHold {
    fn limit(budget: Option<usize>) -> usize {
        budget.unwrap_or(usize::MAX).min(16 << 20)
    }

    fn retain(index: u64, to: Yuv420, picture: &Arc<Frame420>, files: Option<ReadFiles>, budget: Option<usize>) -> Option<Self> {
        let Frame420::Bits8(p) = picture.as_ref() else { return None };
        let bytes = p.y.capacity().checked_add(p.u.capacity())?.checked_add(p.v.capacity())?;
        let reservation = crate::reuse::Reservation::admit(bytes, Some(Self::limit(budget)))?;
        Some(Self { index, to, picture: Arc::clone(picture), files, _reservation: reservation })
    }
}

impl<T: Picture> Held<T> {
    #[cfg(test)]
    pub(crate) fn last_picture(&self, frame: u64) -> Option<Arc<T>> {
        let last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        last.as_ref().filter(|l| l.frame == frame).map(|l| l.picture.clone())
    }

    pub fn new() -> Held<T> {
        let certify = crate::switch::Exact::Affine.on();
        Held { last: Mutex::new(None), rects: Default::default(), looks: Mutex::default(), certify }
    }
}

/// A finished frame that can take over a part of another one.
pub(crate) trait Picture: Send + Sync + Sized {
    type History: Default + Send;
    type Packing: Copy + Send + Sync + PartialEq;

    /// Can a crop be patched directly from independently packed RGBA8?
    fn crop_patches(input: Self::Packing) -> bool;

    fn from_bytes(input: Self::Packing, rgba: Vec<u8>, size: (u32, u32)) -> Self;

    fn from_rows(_input: Self::Packing, _rows: &effectcraft_render::ByteRows<'_>, _size: (u32, u32)) -> Option<Self> {
        None
    }

    /// An already materialized float image destined for ordinary undithered
    /// RGBA8 over a background. Only opaque byte movie inputs can consume it.
    fn from_byte_image(_input: Self::Packing, _img: &Image, _bg: [f32; 3], _size: (u32, u32)) -> Option<Self> {
        None
    }

    /// Packed replacement bytes can prove identity only in the same representation.
    fn packed_rgba(&self) -> Option<&[u8]> {
        None
    }

    /// Apply a draw in frame order. Only movie planes can reuse an earlier patch.
    fn patch_frame(self: &Arc<Self>, part: Vec<u8>, rect: PxRect, (w, _): (u32, u32), _k: u64, _: &mut Self::History) -> Option<Arc<Self>> {
        self.patched(&part, rect, w).map(Arc::new)
    }

    /// This `w`-pixel wide frame with `rect` replaced by the RGBA pixels `part`; `None` for frames
    /// of finer values, which are never drawn in part.
    fn patched(&self, part: &[u8], rect: PxRect, w: u32) -> Option<Self>;

    /// All patches belong to one transition. Do not advance the temporal
    /// predictor per patch or let a single-rectangle prediction survive the split.
    fn patched_parts(&self, parts: Vec<(PxRect, Vec<u8>)>, w: u32) -> Option<Self>;
}

/// What [`Cx::shared`] drew of a frame: all of it, or the RGBA pixels of a rectangle.
enum Drawn<T> {
    Whole(T),
    Part(PxRect, Vec<u8>),
    Parts(Vec<(PxRect, Vec<u8>)>),
}

impl<T: Picture> Drawn<T> {
    /// Damage bounds every possible change. Verify the actual replacements,
    /// including alpha and every disjoint clip, before retaining the old Arc.
    /// This is input equality only. Inter codecs still submit every sample.
    fn unchanged(&self, previous: &T, w: u32, h: u32) -> bool {
        let Some(old) = previous.packed_rgba() else { return false };
        let Some(stride) = (w as usize).checked_mul(4) else { return false };
        if stride == 0 || stride.checked_mul(h as usize) != Some(old.len()) {
            return false;
        }
        let same = |rect: PxRect, bytes: &[u8]| {
            if rect.x1 > w || rect.y1 > h || rect.x0 >= rect.x1 || rect.y0 >= rect.y1 {
                return false;
            }
            let start = rect.x0 as usize * 4;
            let row = (rect.x1 - rect.x0) as usize * 4;
            let region = &old[rect.y0 as usize * stride..rect.y1 as usize * stride];
            bytes.len() == row * (rect.y1 - rect.y0) as usize
                && region.chunks_exact(stride).zip(bytes.chunks_exact(row)).all(|(a, b)| &a[start..start + row] == b)
        };
        match self {
            Self::Whole(_) => false,
            Self::Part(rect, bytes) => same(*rect, bytes),
            Self::Parts(parts) => !parts.is_empty() && parts.iter().all(|(rect, bytes)| same(*rect, bytes)),
        }
    }
}

/// Write the rows of `part` over the `rect` of a frame `w` pixels wide, `samples` to a pixel.
pub(crate) fn patch<T: Copy>(frame: &mut [T], part: &[T], rect: PxRect, w: u32, samples: usize) {
    let (stride, row) = (w as usize * samples, (rect.x1 - rect.x0) as usize * samples);
    let rows = frame.chunks_exact_mut(stride.max(1)).skip(rect.y0 as usize);
    for (to, from) in rows.zip(part.chunks_exact(row.max(1))) {
        to[rect.x0 as usize * samples..][..row].copy_from_slice(from);
    }
}

impl Picture for Vec<u8> {
    type History = ();
    type Packing = ();

    fn crop_patches((): ()) -> bool {
        true
    }

    fn from_bytes((): (), rgba: Vec<u8>, _: (u32, u32)) -> Self {
        rgba
    }

    fn patched(&self, part: &[u8], rect: PxRect, w: u32) -> Option<Self> {
        let mut out = self.clone();
        patch(&mut out, part, rect, w, 4);
        Some(out)
    }

    fn patched_parts(&self, parts: Vec<(PxRect, Vec<u8>)>, w: u32) -> Option<Self> {
        let mut out = self.clone();
        for (rect, part) in parts {
            patch(&mut out, &part, rect, w, 4);
        }
        Some(out)
    }
}

/// Byte and float RGB can have the same output layout but need different rounding.
#[derive(Clone, Copy)]
enum PlaneSource {
    Rgb8(Yuv420),
    Main10,
    Surface(SurfaceFormat),
}

#[derive(Clone, Copy)]
enum GpuResize {
    Off,
    Half,
    Explicit,
}

impl GpuResize {
    fn setting(value: Option<&std::ffi::OsStr>) -> Self {
        match value {
            _ if cfg!(target_arch = "wasm32") => Self::Off,
            None => Self::Half,
            Some(v) if v == "1" => Self::Explicit,
            _ => Self::Off,
        }
    }

    fn allows(self, source: (u32, u32), size: (u32, u32)) -> bool {
        match self {
            Self::Off => false,
            // The device probe exercises half-pixel centres on both axes,
            // including chroma row padding, but no incomplete 2x2 cells.
            Self::Half => {
                size.0.is_multiple_of(2) && size.1.is_multiple_of(2) && size.0.checked_mul(2) == Some(source.0) && size.1.checked_mul(2) == Some(source.1)
            }
            Self::Explicit => true,
        }
    }
}

/// Either representation may be declined independently. Both include
/// the same output filter and use the same visible dimensions.
struct ResizePacking {
    resize: SurfaceResize,
    surface: Option<SurfaceFormat>,
    planar: Option<Conversion420>,
}

enum PendingPicture<'a> {
    Planar(Pending420<'a>),
    Mapped(Pending420<'a, effectcraft_render::SurfaceLease>),
    SurfaceCopy(Pending420<'a, Vec<u8>>),
}

fn valid_surface(lease: &effectcraft_render::SurfaceLease, format: SurfaceFormat, (w, h): (u32, u32)) -> bool {
    lease.size == (w, h) && lease.format == format && valid_surface_bytes(lease.bytes(), format, (w, h))
}

fn valid_surface_bytes(bytes: &[u8], format: SurfaceFormat, (w, h): (u32, u32)) -> bool {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return false;
    }
    let pixels = u64::from(w) * u64::from(h);
    let Some(samples) = pixels.checked_add(pixels / 2) else { return false };
    if let SurfaceFormat::Nv12 { .. } = format {
        if bytes.len() as u64 != samples {
            return false;
        }
        let (y, uv) = bytes.split_at(pixels as usize);
        return limited::nv12(y, uv);
    }
    if samples.checked_mul(2) != Some(bytes.len() as u64) {
        return false;
    }
    // Preserve the planar Main10 precision and video-range guard. A
    // low-aligned picture has the same byte length as a P010 surface.
    let (y, uv) = bytes.split_at(pixels as usize * 2);
    limited::p010(y, uv)
}

impl PlaneSource {
    fn planar(self) -> Self {
        match self {
            Self::Surface(SurfaceFormat::Nv12 { .. }) => Self::Rgb8(Yuv420::default()),
            Self::Surface(SurfaceFormat::P010Le) => Self::Main10,
            other => other,
        }
    }

    fn output(self) -> Yuv420 {
        match self {
            Self::Rgb8(to) => to,
            Self::Main10 | Self::Surface(SurfaceFormat::P010Le) => Codes420::Ten.into(),
            Self::Surface(SurfaceFormat::Nv12 { .. }) => Yuv420::default(),
        }
    }

    fn accepts(self, frame: &Frame420) -> bool {
        if let (Self::Surface(SurfaceFormat::Nv12 { .. }), Frame420::Bits8(p)) = (self, frame) {
            return limited::planar8(&p.y, &p.u, &p.v);
        }
        match (self.planar(), frame) {
            (Self::Main10, Frame420::Bits10(p)) => {
                // Reject full-range or high-aligned samples before the encoder sees them.
                limited::planar(&p.y, &p.u, &p.v)
            }
            (Self::Main10 | Self::Surface(_), _) => false,
            (Self::Rgb8(to), _) => matches!(frame, Frame420::Bits10(_)) == (to.codes == Codes420::Ten),
        }
    }
}

/// Only a full canvas may enter a sink that applies the output crop itself.
enum Sample {
    Full(Image),
    Cropped { img: Image, visible: (u32, u32) },
}

impl Sample {
    fn finish(self, cx: &Cx<'_>) -> Image {
        match self {
            Self::Full(img) => cx.crop_resize(img),
            Self::Cropped { img, visible: (w, h) } => cx.resize_cropped(img, w, h),
        }
    }
}

#[derive(Clone, Copy)]
enum GpuMemory {
    Allocator(Option<FrameMemory>),
    Shared(FrameMemory),
}

struct GpuLimit {
    frames: usize,
    reason: String,
    estimated: bool,
}

// Pending maps may still have the submitting frame's textures in use.
// Price each extra recording and every storage/staging pair together.
fn estimated_plane_window(memory: FrameMemory, caps: Inflight, slots: impl Fn(u64) -> usize) -> (usize, usize) {
    if memory.frame == 0 || memory.peak == 0 {
        return (1, 1);
    }
    let room = memory.budget.saturating_sub(memory.peak).saturating_sub(memory.reserve);
    let max = if caps.gpu.is_some_and(|n| n > 1) { GPU_INFLIGHT_MAX } else { 2 };
    let max = max.min(caps.cpu.unwrap_or(max));
    for depth in (2..=max).rev() {
        let extra = memory.frame.saturating_mul((depth - 1) as u64);
        if let Some(left) = room.checked_sub(extra)
            && slots(left) >= depth
        {
            return (depth, if depth > 2 { 2 } else { 1 });
        }
    }
    (1, 1)
}

/// A job being exported: the job, the project with the Render Settings overrides applied, the
/// job's layer cache and per-frame timing for the render log.
pub(crate) struct Cx<'a> {
    /// Each closed group gets an even share of the bitrate ([`crate::export_even_groups_async`]).
    pub even_groups: bool,
    pub(crate) source_link: Option<Box<crate::intermediate::avc::Link>>,
    // All queue siblings share the original project, before render overrides.
    pub(crate) staged_project: std::sync::OnceLock<Arc<Project>>,
    pub(crate) linked_samples: std::sync::OnceLock<u64>,
    pub(crate) cut_groups: Option<crate::cuts::Cuts>,
    pub(crate) intermediate: Option<Box<crate::ProResIntermediate>>,
    #[cfg(feature = "sealed-track")]
    pub(crate) sealing_avc: bool,
    master: master::Master,
    pub(crate) passed_through: std::sync::OnceLock<&'static str>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) frontier_pictures: Option<Arc<crate::frontier::Pictures>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) frontier_cycle: Option<crate::frontier::Cycle>,
    sequence_overlap: std::sync::atomic::AtomicU64,
    pub(crate) sequence_repeats: std::sync::atomic::AtomicU64,
    pub(crate) matte_hits: std::sync::atomic::AtomicU64,
    pub(crate) png_arena: std::sync::OnceLock<Option<crate::png_arena::Arena>>,
    pub png: std::sync::OnceLock<crate::sequence_encode::Png>,
    pub(crate) pcm_level: std::sync::OnceLock<String>,
    pub h264_auto: std::sync::OnceLock<crate::preset::Decision>,
    pub vector_failure: std::sync::OnceLock<String>,
    /// [`Renderer::partial`]
    partial: std::sync::atomic::AtomicBool,
    pub job: &'a Job<'a>,
    /// Share the immutable render snapshot with the expression graph.
    pub project: Arc<Project>,
    pub(crate) planned_expr: std::sync::OnceLock<Option<Box<dyn effectcraft_render::ExprHost>>>,
    object_matte_warning: std::sync::Once,
    /// Processed layer buffers shared by the job's frames, as the viewer's layer cache: static
    /// and transform-only layers render once per job (the GPU compositor then uploads them
    /// once). One per compositor; the job's own (dropped with it) or a Render Queue run's.
    caches: Caches<'a>,
    previews: Option<&'a PreviewCache>,
    preview_lookups: std::sync::atomic::AtomicU64,
    effect_plan: Option<EffectPlan>,
    /// This job's own ([`Renderer::job`]).
    number: u64,
    /// The compositor the job renders on, once chosen ([`Cx::backend`]).
    choice: Mutex<Option<Choice>>,
    /// GPU frames rendered at once and why, once settled ([`Cx::gpu_inflight`]).
    gpu_frames: Mutex<Option<GpuLimit>>,
    /// A frame has rendered on the GPU compositor: its memory can be measured.
    gpu_rendered: std::sync::atomic::AtomicBool,
    movie_traffic_start: Option<effectcraft_render::MovieTraffic>,
    /// A slow pack or readback reduces lookahead until a single frame is fast again.
    slow_planes: std::sync::atomic::AtomicBool,
    /// Frames asked of the GPU compositor that ended with the GPU unavailable: they fell back
    /// to the CPU after the job started.
    gpu_fallback_frames: std::sync::atomic::AtomicU64,
    /// Auto's CPU frames in flight once settled ([`Cx::auto_cpu_frames`]; `Some(None)`: not
    /// capped).
    cpu_frames: Mutex<Option<Option<usize>>>,
    free: std::sync::OnceLock<Option<u64>>,
    pub(crate) gop_memory: std::sync::OnceLock<Option<u64>>,
    pub(crate) gop_small_cpu_decline: std::sync::OnceLock<()>,
    pub(crate) gop_decoders: std::sync::OnceLock<Option<crate::gop::Decoders>>,
    /// Static eligibility only. Each GOP pass still checks the renderer and its own frame keys.
    gop_holds: std::sync::OnceLock<bool>,
    gop_spans: std::sync::OnceLock<Option<crate::cert::still::StillSpans<'a>>>,
    retained_gop_picture: Mutex<Option<GopHold>>,
    card_movers: std::sync::OnceLock<Option<Vec<effectcraft_project::LayerId>>>,
    exact_holds: bool,
    /// Frames of one group pass with one picture key are drawn once ([`Cx::keyed_gop`]).
    keyed_holds: bool,
    /// One policy for every encoder lane, restart and retained group address.
    pub(crate) av1_displays: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// Opt-in only. Filled after a completed variable-duration MP4 with
    /// (actual IDR encodes, written video samples, duration proof).
    pub(crate) hevc_vfr: Option<std::sync::OnceLock<(u64, u64, &'static str)>>,
    /// Opt-in raw MOV. Counts full video payloads omitted on successful finish.
    pub(crate) raw_mov_vfr: Option<std::sync::OnceLock<u64>>,
    pub(crate) splice_replay: bool,
    sparse_tiles: bool,
    split_damage: bool,
    covered_holds: bool,
    window_grades: bool,
    pub(crate) png_census: Option<Instant>,
    damage_census: bool,
    clip_crop: bool,
    damage_bands: bool,
    cpu_sink: bool,
    main10_geometry: bool,
    main10_packs: std::sync::atomic::AtomicU64,
    // An explicit switch precludes automatic admission. Otherwise only a
    // selected software encoder may admit rows, including after a refusal.
    hevc_rows: std::sync::OnceLock<bool>,
    packed_row_frames: std::sync::atomic::AtomicUsize,
    gpu_fused_resize: GpuResize,
    gpu_planar_resize: GpuResize,
    /// (output frame, seconds) of every rendered frame (Plus Per Frame Info logs).
    pub frame_times: Option<Mutex<Vec<(u64, f64)>>>,
    /// Files written to an overflow folder.
    pub overflowed: Mutex<Vec<String>>,
    written: Mutex<out::Written>,
    hardware: std::sync::OnceLock<Result<crate::hardware::Receipt, String>>,
    /// Presence proves open refused before any speculative drawing. The
    /// value separately grants strict software packet reuse. A private
    /// duration track needs only the refusal and supplies its own proof.
    pub(crate) hardware_open_refused: std::sync::OnceLock<bool>,
    // Intra-movie replay has no relationship to the disk cache hit counter.
    repeat_plan: std::sync::OnceLock<u64>,
    repeat_loaded: std::sync::atomic::AtomicU64,
    pub(crate) repeat_miss: std::sync::OnceLock<GroupMiss>,
    replay_plan: std::sync::OnceLock<u64>,
    replay_written: std::sync::atomic::AtomicU64,
    pub(crate) replay_miss: std::sync::OnceLock<ReplayMiss>,
    pending: out::Pending,
    /// Busy time per stage, for the log's timing line (#3713).
    phases: Phases,
    /// Set before admission, even when Kept awaits a hardware refusal.
    pub(crate) rate_reuse: crate::kept::RateReuse,
    /// What earlier exports encoded, and this one ([`crate::kept`]).
    /// External requests leave this empty until an eligible open refusal.
    pub(crate) kept: std::sync::OnceLock<crate::kept::Kept<'a>>,
}

/// The stages of a job whose busy time is measured.
#[derive(Clone, Copy)]
pub(crate) enum Stage {
    /// Rendering frames (and, for formats that encode and write inside the frame loop, that too).
    Render,
    Encode,
    Write,
    Audio,
    /// An encoder that writes as it encodes (the GIF writer): the two are not apart.
    EncodeWrite,
}

/// Busy time per [`Stage`] in nanoseconds. The stages overlap (the encoder works on one batch
/// while the next renders), so each is its own total, not a share of the wall time.
#[derive(Default)]
struct Phases {
    nanos: [std::sync::atomic::AtomicU64; 5],
    /// Bit per stage that was timed: a stage a format doesn't have has no time, not zero.
    used: std::sync::atomic::AtomicU8,
}

impl Phases {
    fn add(&self, stage: Stage, since: Instant) {
        self.record(stage, since.elapsed());
    }
    fn record(&self, stage: Stage, elapsed: std::time::Duration) {
        self.used.fetch_or(1 << stage as u8, std::sync::atomic::Ordering::Relaxed);
        let n = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        if let Some(slot) = self.nanos.get(stage as usize) {
            slot.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
    }
    fn seconds(&self, stage: Stage) -> f64 {
        self.nanos.get(stage as usize).map_or(0.0, |n| n.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9)
    }
    /// The stage's busy time, or `None` when the format never timed it.
    fn measured(&self, stage: Stage) -> Option<f64> {
        (self.used.load(std::sync::atomic::Ordering::Relaxed) & (1 << stage as u8) != 0).then(|| self.seconds(stage))
    }
}

/// Jobs so far.
static JOBS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A job's layer caches: its own, or those of the Render Queue run it belongs to.
enum Caches<'a> {
    Own { gpu: std::sync::Arc<LayerCache>, cpu: std::sync::Arc<LayerCache> },
    Run(crate::JobCaches<'a>),
}

impl Caches<'_> {
    fn of(&self, r: crate::JobRenderer) -> &LayerCache {
        match (self, r) {
            (Caches::Own { gpu, .. }, crate::JobRenderer::Gpu) => gpu,
            (Caches::Own { cpu, .. }, crate::JobRenderer::Cpu) => cpu,
            (Caches::Run(c), crate::JobRenderer::Gpu) => c.gpu,
            (Caches::Run(c), crate::JobRenderer::Cpu) => c.cpu,
        }
    }
}

impl<'a> std::ops::Deref for Cx<'a> {
    type Target = Job<'a>;
    fn deref(&self) -> &Job<'a> {
        self.job
    }
}

/// Resolve project-wide render settings before the first frame. Best Settings
/// requests both composition switches on, which is already the usual state.
/// Preserve the immutable job snapshot and each unchanged composition in it.
fn render_project(source: &Project, s: &effectcraft_project::render_queue::RenderSettings, snapshot: Option<&Arc<Project>>) -> Arc<Project> {
    // A derivative job can replace its project but inherit the old options.
    // Graph evaluation relies on identity, not just matching composition IDs.
    let mut project = match snapshot {
        Some(owner) if std::ptr::eq(owner.as_ref(), source) => Arc::clone(owner),
        _ => Arc::new(source.clone()),
    };
    // Depth applies to every layer and effect, including nested comps (#2022).
    let depth = s.color_depth.resolve(source.settings.bit_depth);
    if depth != source.settings.bit_depth {
        Arc::make_mut(&mut project).settings.bit_depth = depth;
    }
    let force = |setting| match setting {
        SwitchOverride::Current => None,
        SwitchOverride::OnForChecked => Some(true),
        SwitchOverride::OffForAll => Some(false),
    };
    let blending = force(s.frame_blending);
    let blur = force(s.motion_blur_override());
    let effects = match s.effects {
        EffectsMode::Current => None,
        EffectsMode::AllOn => Some(true),
        EffectsMode::AllOff => Some(false),
    };
    let clear_solo = s.solo == CurrentOrOff::AllOff;
    let check_layers = effects.is_some() || clear_solo;
    if !check_layers && blending.is_none() && blur.is_none() {
        return project;
    }
    let changes_layer = |l: &effectcraft_project::Layer| effects.is_some_and(|on| l.switches.effects != on) || (clear_solo && l.switches.solo);
    for (id, original) in source.comps() {
        let frame_blending = blending.unwrap_or(original.enable_frame_blending);
        let motion_blur = blur.unwrap_or(original.enable_motion_blur);
        // Even comp_mut alone would detach a shared composition. Inspect the
        // source before touching either level of the copy-on-write snapshot.
        if frame_blending == original.enable_frame_blending
            && motion_blur == original.enable_motion_blur
            && (!check_layers || !original.layers.iter().any(changes_layer))
        {
            continue;
        }
        let Some(c) = Arc::make_mut(&mut project).comp_mut(*id) else { continue };
        c.enable_frame_blending = frame_blending;
        c.enable_motion_blur = motion_blur;
        if check_layers {
            for l in c.layers.iter_mut_where(changes_layer) {
                if let Some(on) = effects {
                    l.switches.effects = on;
                }
                if clear_solo {
                    l.switches.solo = false;
                }
            }
        }
    }
    project
}

impl Drop for Cx<'_> {
    fn drop(&mut self) {
        for r in [crate::JobRenderer::Gpu, crate::JobRenderer::Cpu] {
            self.caches.of(r).forget_job();
        }
    }
}

fn stream_bytes(om: &OutputModule, w: u32, h: u32, frames: u64, fps: f64, with_audio: bool) -> u64 {
    let payload = effectcraft_project::render_queue::payload_bytes_per_frame(om, w, h, fps, with_audio);
    // Round up once and saturate at u64::MAX for exceptionally long spans.
    (1024.0 + (payload + 16.0) * frames as f64).ceil() as u64
}

impl<'a> Cx<'a> {
    pub fn new(job: &'a Job<'a>) -> Cx<'a> {
        Self::with_sink_setting(job, std::env::var_os("EFFECTCRAFT_TESSERA_SINK").map(|v| v == "1"))
    }

    fn with_sink_setting(job: &'a Job<'a>, sink: Option<bool>) -> Cx<'a> {
        let project = render_project(job.project, job.settings, job.options.project_snapshot);
        Self::configured(job, sink, job.options.caches, project)
    }

    // Dropping a context forgets job-local cache entries. A speculative
    // software lookup must never retire entries in the real export's caches.
    pub(crate) fn history_candidate(&self) -> Cx<'a> {
        // Expression specialization checks the exact composition address.
        // Resolving queue overrides twice could detach the two compositions.
        Self::configured(self.job, std::env::var_os("EFFECTCRAFT_TESSERA_SINK").map(|v| v == "1"), None, Arc::clone(&self.project))
    }

    fn configured(job: &'a Job<'a>, sink: Option<bool>, run_caches: Option<crate::JobCaches<'a>>, project: Arc<Project>) -> Cx<'a> {
        let frame_times = (job.options.log == RenderLog::PlusPerFrameInfo).then(|| Mutex::new(Vec::new()));
        let resize = job.output.resize;
        // The native Main10 writer can apply geometry in the final float-to-code
        // pass. Keep the other sink experiments separate and honour an opt-out.
        let main10_geometry = !cfg!(target_arch = "wasm32")
            && sink.is_none()
            && (job.output.crop.enabled || resize.enabled)
            && (!resize.enabled || resize.quality == ResizeQuality::High);
        let caches = match run_caches {
            Some(c) => Caches::Run(c),
            None => {
                // (in the memory accountant's common budget: they give way with the other caches)
                let budget = job.options.cache_budget.unwrap_or(CACHE_BUDGET);
                let (gpu, cpu) = (std::sync::Arc::new(LayerCache::new(budget)), std::sync::Arc::new(LayerCache::new(budget)));
                let accountant = effectcraft_render::memory::Accountant::global();
                for cache in [&gpu, &cpu] {
                    cache.limit_for_single_output();
                    let holder: std::sync::Arc<dyn effectcraft_render::memory::MemoryHolder> = cache.clone();
                    accountant.register(&holder);
                }
                Caches::Own { gpu, cpu }
            }
        };
        // With deferred readbacks, buffers computed from a missed pass's placeholders are not kept.
        for r in [crate::JobRenderer::Gpu, crate::JobRenderer::Cpu] {
            caches.of(r).set_gate(job.accel.and_then(|a| a.miss_gate()));
        }
        let cx = Cx {
            sequence_overlap: Default::default(),
            sequence_repeats: Default::default(),
            matte_hits: Default::default(),
            png_arena: Default::default(),
            png: Default::default(),
            pcm_level: Default::default(),
            h264_auto: Default::default(),
            vector_failure: Default::default(),
            partial: Default::default(),
            job,
            project,
            planned_expr: Default::default(),
            object_matte_warning: std::sync::Once::new(),
            caches,
            previews: job.options.kept.and_then(|cache| cache.previews.as_ref()),
            preview_lookups: Default::default(),
            effect_plan: (!cfg!(target_arch = "wasm32") && job.options.strict_footage && frame_times.is_none() && crate::switch::Exact::EffectPlan.on())
                .then(EffectPlan::default),
            number: JOBS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            choice: Mutex::new(None),
            gpu_frames: Mutex::new(None),
            gpu_rendered: Default::default(),
            movie_traffic_start: job.accel.and_then(|a| a.movie_traffic()),
            slow_planes: std::sync::atomic::AtomicBool::new(true),
            gpu_fallback_frames: Default::default(),
            cpu_frames: Mutex::new(None),
            free: Default::default(),
            gop_memory: Default::default(),
            gop_small_cpu_decline: Default::default(),
            gop_decoders: Default::default(),
            gop_holds: Default::default(),
            gop_spans: Default::default(),
            sparse_tiles: crate::switch::Exact::Tiles.on(),
            split_damage: crate::switch::Exact::SplitDamage.on(),
            covered_holds: crate::switch::Exact::CoveredHolds.on(),
            window_grades: crate::switch::Exact::WindowGrades.on(),
            png_census: (job.output.format == OutputFormat::PngSequence && std::env::var_os("EFFECTCRAFT_PNG_CENSUS").is_some_and(|v| v == "1"))
                .then(Instant::now),
            damage_census: std::env::var_os("EFFECTCRAFT_SPLIT_CENSUS").is_some_and(|v| v == "1"),
            damage_bands: crate::switch::Exact::DamageBands.on(),
            clip_crop: job.output.crop.enabled && crate::switch::Exact::Crop.allowed(),
            retained_gop_picture: Mutex::default(),
            card_movers: Default::default(),
            av1_displays: (!cfg!(target_arch = "wasm32") && std::env::var("EFFECTCRAFT_AV1_HOLDS").is_ok_and(|v| v == "1")).then(Default::default),
            raw_mov_vfr: (!cfg!(target_arch = "wasm32") && std::env::var("EFFECTCRAFT_RAW_MOV_VFR").is_ok_and(|v| v == "1")).then(Default::default),
            hevc_vfr: (!cfg!(target_arch = "wasm32") && std::env::var("EFFECTCRAFT_HEVC_VFR").is_ok_and(|v| v == "1")).then(Default::default),
            splice_replay: !cfg!(target_arch = "wasm32") && std::env::var("EFFECTCRAFT_SPLICE_REPLAY").is_ok_and(|v| v == "1"),
            exact_holds: crate::switch::Exact::Holds.on(),
            keyed_holds: crate::switch::Exact::Holds.allowed(),
            gpu_planar_resize: GpuResize::setting(std::env::var_os("EFFECTCRAFT_GPU_PLANAR_RESIZE").as_deref()),
            gpu_fused_resize: GpuResize::setting(std::env::var_os("EFFECTCRAFT_GPU_FUSED_RESIZE").as_deref()),
            cpu_sink: !cfg!(target_arch = "wasm32") && sink == Some(true),
            main10_geometry,
            main10_packs: Default::default(),
            hevc_rows: if sink.is_some() || std::env::var_os("EFFECTCRAFT_TESSERA").is_some_and(|v| v != "1") {
                std::sync::OnceLock::from(false)
            } else {
                Default::default()
            },
            packed_row_frames: Default::default(),
            frame_times,
            overflowed: Mutex::new(vec![]),
            written: Mutex::default(),
            hardware: Default::default(),
            hardware_open_refused: Default::default(),
            repeat_plan: Default::default(),
            repeat_loaded: Default::default(),
            repeat_miss: Default::default(),
            replay_plan: Default::default(),
            replay_written: Default::default(),
            replay_miss: Default::default(),
            pending: out::Pending::new(job.options.strict_sink_budget),
            phases: Phases::default(),
            even_groups: false,
            source_link: None,
            staged_project: Default::default(),
            linked_samples: Default::default(),
            cut_groups: None,
            intermediate: None,
            #[cfg(feature = "sealed-track")]
            sealing_avc: false,
            master: Default::default(),
            passed_through: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            frontier_pictures: None,
            rate_reuse: crate::kept::RateReuse::Whole,
            #[cfg(not(target_arch = "wasm32"))]
            frontier_cycle: None,
            // Only built-in encoders may inspect or publish cached packets.
            kept: if job.options.log == RenderLog::PlusPerFrameInfo || (job.options.hardware.is_some() && crate::hardware::takes(job.output.format)) {
                Default::default()
            } else {
                crate::kept::Kept::new(job).map_or_else(Default::default, std::sync::OnceLock::from)
            },
        };
        if let Some(c) = cx.fixed_choice(std::env::var(RENDERER_ENV).ok().as_deref()) {
            cx.decide(c);
        }
        cx
    }

    pub(crate) fn note_hardware(&self, result: Result<crate::hardware::Receipt, String>) {
        match &result {
            Ok(receipt) => log::info!(target: "effectcraft_export", "{}: {}", self.options.label, receipt.description),
            Err(why) => log::warn!(target: "effectcraft_export", "{}: hardware encoding was not used: {why}", self.options.label),
        }
        let _ = self.hardware.set(result);
    }

    /// Run `f` and add its time to `stage`'s busy time. Formats that encode and write outside
    /// the frame loop time those stages this way; a stage never timed is reported as measured
    /// together with rendering.
    pub(crate) fn timed<T>(&self, stage: Stage, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let out = f();
        self.add_time(stage, t);
        out
    }

    /// [`Cx::timed`] when `on`; otherwise just run `f` (a stage the job doesn't have).
    pub(crate) fn timed_if<T>(&self, on: bool, stage: Stage, f: impl FnOnce() -> T) -> T {
        if on { self.timed(stage, f) } else { f() }
    }

    /// Add the time since `since` to `stage`'s busy time (where a closure cannot wrap the work).
    pub(crate) fn add_time(&self, stage: Stage, since: Instant) {
        self.phases.add(stage, since);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn audio_work(&self, elapsed: std::time::Duration) {
        self.phases.record(Stage::Audio, elapsed);
    }

    pub(crate) fn plan_repeats(&self, frames: u64) {
        let _ = self.repeat_plan.set(frames);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn repeats_planned(&self) -> bool {
        self.repeat_plan.get().is_some()
    }

    pub(crate) fn loaded_repeat(&self, frames: u64) {
        self.repeat_loaded.fetch_add(frames, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn fallback_replay_allowed(&self) -> bool {
        self.hardware_open_refused.get().copied().unwrap_or(false)
    }

    /// A refusal receipt alone is insufficient. A local first-submit
    /// failure also produces one, after speculative rendering.
    pub(crate) fn allows_builtin_replay(&self, comp: &Comp) -> bool {
        self.job.options.hardware.is_none()
            || (self.fallback_replay_allowed()
                && matches!(self.output.format, OutputFormat::Hevc | OutputFormat::Av1)
                && self.output.codec.rate_control == crate::render_queue::RateControlMode::Quality
                && matches!(self.hardware.get(), Some(Err(_)))
                && period::fallback_sources(comp))
    }

    pub(crate) fn plan_replay(&self, frames: u64) {
        let _ = self.replay_plan.set(frames);
    }

    pub(crate) fn wrote_replay(&self, frames: u64) {
        self.replay_written.fetch_add(frames, std::sync::atomic::Ordering::Relaxed);
    }

    fn describe_reuse(&self, label: &mut String, frames: u64, reused_frames: u64) {
        if frames > 0 && reused_frames == frames && self.hardware.get().is_none() && self.options.hardware.is_some_and(|p| p.prefer_complete_history()) {
            label.push_str(", complete cached software video reused before automatic hardware selection");
        }
        if reused_frames > 0 && matches!(self.hardware.get(), Some(Err(_))) && crate::hardware::takes(self.job.output.format) {
            if reused_frames == frames {
                label.push_str(", complete cached software video reused");
            } else if reused_frames < frames {
                label.push_str(&format!(", cached software groups reused for {reused_frames} of {frames} frames"));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if frames > 0 && self.kept.get().is_some_and(crate::kept::Kept::streamed_history) {
            label.push_str(", streamed complete video from disk");
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(kept) = self.kept.get() {
            let hits = kept.input_hits.load(std::sync::atomic::Ordering::Relaxed);
            if hits > 0 {
                label.push_str(&format!(", {hits} cached inputs re-encoded"));
            }
        }
    }

    /// Where the job's time went, for the render log and the [`crate::Report`].
    pub(crate) fn timing(&self, wall: f64, frames: u64) -> RenderTiming {
        let reused_frames = self.kept.get().map_or(0, |k| k.reused.load(std::sync::atomic::Ordering::Relaxed));
        let group_repeats = self.repeat_plan.get().map(|&planned_frames| GroupRepeats {
            planned_frames,
            loaded_frames: self.repeat_loaded.load(std::sync::atomic::Ordering::Relaxed),
            first_miss: self.repeat_miss.get().copied(),
        });
        let movie_replay =
            matches!(self.job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::ProRes | OutputFormat::WebM);
        let packet_replay = self.replay_plan.get().filter(|_| movie_replay).map(|&planned_frames| PacketReplay {
            planned_frames,
            muxed_frames: self.replay_written.load(std::sync::atomic::Ordering::Relaxed),
            first_miss: self.replay_miss.get().copied(),
        });
        RenderTiming {
            wall_seconds: wall,
            render_seconds: self.phases.seconds(Stage::Render),
            encode_seconds: self.phases.measured(Stage::Encode),
            write_seconds: self.phases.measured(Stage::Write),
            encode_write_seconds: self.phases.measured(Stage::EncodeWrite),
            audio_seconds: self.phases.measured(Stage::Audio),
            frames,
            frames_per_second: if wall > 0.0 { frames as f64 / wall } else { 0.0 },
            renderer: self.renderer_label(movie_replay),
            gpu_fallback_frames: self.gpu_fallback_frames.load(std::sync::atomic::Ordering::Relaxed),
            reused_frames,
            group_repeats,
            packet_replay,
            movie: None,
            encoder: self.encoder_label(frames, reused_frames, group_repeats, packet_replay),
        }
    }

    fn renderer_label(&self, movie_replay: bool) -> String {
        self.choice().filter(|_| self.passed_through.get().is_none()).map_or_else(
            || "none was needed".to_string(),
            |c| {
                let mut label = self.describe(&c);
                if movie_replay
                    && let Some(start) = self.movie_traffic_start
                    && let Some(end) = self.job.accel.and_then(|a| a.movie_traffic())
                    && let Some(detail) = movie_transfers(start, end)
                {
                    label.push_str(&detail);
                }
                label
            },
        )
    }

    fn encoder_label(&self, frames: u64, reused_frames: u64, group_repeats: Option<GroupRepeats>, packet_replay: Option<PacketReplay>) -> String {
        if let Some(&copied) = self.linked_samples.get().filter(|&&n| n == frames) {
            let method = self.passed_through.get().copied().unwrap_or("remuxed original samples");
            format!("AVC source passthrough ({method}): {copied} samples copied, 0 re-encoded")
        } else if let Some(method) = self.passed_through.get() {
            format!("{}, intermediate passthrough ({method})", self.master_description())
        } else if frames == 0 && self.hardware.get().is_none() && self.options.hardware.is_some_and(|hook| hook.requires_hardware_api()) {
            format!("{}, hardware required, no encoder receipt", self.output.format.label())
        } else {
            let mut label = describe_encoder(self.job.output, self.hardware.get());
            if let Some(&copied) = self.linked_samples.get() {
                label.push_str(&format!(", AVC source passthrough: {copied} samples copied, {} re-encoded", frames.saturating_sub(copied)));
            } else if self.source_link.is_some() {
                label.push_str(", AVC source passthrough declined");
            }
            let previews = self.preview_lookups.load(std::sync::atomic::Ordering::Relaxed);
            if previews > 0 {
                label.push_str(&format!(", {previews} exact CPU preview lookup hits"));
            }
            if self.job.output.format == OutputFormat::ProRes {
                label.push_str(", ");
                label.push_str(&self.master_description());
            }
            if let Some(level) = self.pcm_level.get() {
                label.push_str(&format!(", {level}"));
            }
            if frames > 0 && self.job.options.fragmented_mp4.is_some() {
                label.push_str(", fragmented MP4");
            }
            self.describe_reuse(&mut label, frames, reused_frames);
            if let Some(choice) = self.h264_auto.get().filter(|_| !matches!(self.hardware.get(), Some(Ok(_)))) {
                label.push_str(&choice.summary());
            } else if self.output.format == OutputFormat::H264
                && self.output.h264_preset == crate::render_queue::H264Preset::Auto
                && matches!(self.hardware.get(), Some(Ok(_)))
            {
                label.push_str(", Auto accepted the configured provider's settings");
            }
            if let Some(png @ crate::sequence_encode::Png::Level(_)) = self.png.get() {
                label.push_str(&format!(", {}", png.description()));
            }
            if let Some(saved) = self.raw_mov_vfr.as_ref().and_then(|v| v.get()) {
                label.push_str(&format!(", raw MOV VFR, {saved} duplicate samples omitted"));
            }
            if let Some((encodes, samples, proof)) = self.hevc_vfr.as_ref().and_then(|v| v.get()) {
                label.push_str(&format!(", VFR, {encodes} IDR encodes, {samples} video samples, duration proof by {proof}"));
            } else if self.output.format == OutputFormat::Hevc && self.hevc_vfr.is_some() && frames > 0 {
                label.push_str(", variable durations requested but unused");
            }
            let rows = self.packed_row_frames.load(std::sync::atomic::Ordering::Relaxed);
            if rows > 0 {
                label.push_str(&format!(", {rows} direct CPU row packs"));
            }
            let packs = self.main10_packs.load(std::sync::atomic::Ordering::Relaxed);
            if packs > 0 {
                label.push_str(&format!(", {packs} direct CPU Main10 packs"));
            }
            if let Some(displays) = &self.av1_displays {
                let skipped = displays.load(std::sync::atomic::Ordering::Relaxed);
                if skipped > 0 {
                    label.push_str(&format!(", {skipped} AV1 inter encodes skipped"));
                }
            }
            let hits = self.matte_hits.load(std::sync::atomic::Ordering::Relaxed);
            if hits > 0 {
                label.push_str(&format!(", {hits} matte encodes reused"));
            }
            let scheduled = self.sequence_overlap.load(std::sync::atomic::Ordering::Relaxed);
            if scheduled > 0 {
                let task = if self.job.output.format == OutputFormat::TargaSequence { "Targa packing" } else { "compression" };
                label.push_str(&format!(", {scheduled} pictures scheduled for overlapping {task}"));
            }
            if let Some(groups) = group_repeats {
                label.push_str(&format!(", repeated groups planned {} frames, loaded {}", groups.planned_frames, groups.loaded_frames));
                if let Some(miss) = groups.first_miss {
                    label.push_str(&format!(", first repeat miss at frame {} ({:?})", miss.frame, miss.stage));
                }
            }
            let repeats = self.sequence_repeats.load(std::sync::atomic::Ordering::Relaxed);
            if repeats > 0 {
                label.push_str(&format!(", {repeats} files reused within this sequence"));
            }
            if self.job.output.format == OutputFormat::PngSequence
                && let Some(planned) = self.replay_plan.get()
            {
                let written = self.replay_written.load(std::sync::atomic::Ordering::Relaxed);
                label.push_str(&format!(", PNG cycle planned {planned} frames, wrote {written}"));
            }
            if let Some(replay) = packet_replay {
                label.push_str(&format!(", in-movie replay planned {} frames, muxed {}", replay.planned_frames, replay.muxed_frames));
                if let Some(miss) = replay.first_miss {
                    label.push_str(&format!(", first replay miss ({miss:?})"));
                }
            }
            label
        }
    }

    /// The project's compositor: the GPU's for GPU Acceleration with an accelerator.
    fn project_renderer(&self) -> crate::JobRenderer {
        if self.project.settings.gpu_acceleration && self.job.accel.is_some() { crate::JobRenderer::Gpu } else { crate::JobRenderer::Cpu }
    }

    /// The job's compositor when it is decided without measuring: the queue item's first
    /// output module's, the project's when there is nothing to choose between (Software Only,
    /// no accelerator, deferred readbacks), or `env` ([`RENDERER_ENV`]). `None`: measure.
    fn fixed_choice(&self, env: Option<&str>) -> Option<Choice> {
        let fixed = |renderer, why| Some(Choice { renderer, gpu_ms: None, cpu_ms: None, why });
        if self.project_renderer() == crate::JobRenderer::Cpu {
            // A project that asks for the GPU but has no accelerator in this session (the headless
            // CLI without `--gpu`) renders on the CPU: say so, not "the project's renderer".
            let why = if self.project.settings.gpu_acceleration { "no GPU compositor is attached to this session" } else { "the project's renderer" };
            return fixed(crate::JobRenderer::Cpu, why);
        }
        if self.deferred() {
            return fixed(crate::JobRenderer::Gpu, "the project's renderer");
        }
        let shared = self.job.options.renderer.and_then(|s| *s.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let shared = match shared {
            Some(Backend::Gpu) => Some(crate::JobRenderer::Gpu),
            Some(Backend::Cpu) => Some(crate::JobRenderer::Cpu),
            Some(Backend::Auto) | None => None,
        };
        if let Some(r) = shared {
            return Some(Choice { renderer: r, gpu_ms: None, cpu_ms: None, why: "as the queue item's first output module" });
        }
        match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("gpu") => fixed(crate::JobRenderer::Gpu, "set by EFFECTCRAFT_RQ_RENDERER"),
            Some("cpu") => fixed(crate::JobRenderer::Cpu, "set by EFFECTCRAFT_RQ_RENDERER"),
            None | Some("" | "auto") => None,
            Some(v) => {
                log::warn!(target: "effectcraft_export", "{RENDERER_ENV}={v:?} is not gpu, cpu or auto: measuring");
                None
            }
        }
    }

    /// Settle the job's compositor (once): remember it for the queue item's other output
    /// modules and say so in the log.
    fn decide(&self, c: Choice) {
        let mut slot = self.choice.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        *slot = Some(c);
        if let Some(shared) = self.job.options.renderer {
            let mut shared = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if shared.is_none_or(|b| b == Backend::Auto) {
                *shared = Some(match c.renderer {
                    crate::JobRenderer::Gpu => Backend::Gpu,
                    crate::JobRenderer::Cpu => Backend::Cpu,
                });
            }
        }
        log::info!(target: "effectcraft_export", "{}: {}", self.job.options.label, self.describe(&c));
    }

    /// Settle on the compositor that drew the frames taken from an earlier export, for the rest to
    /// match them.
    pub(crate) fn decide_as_kept(&self, renderer: crate::JobRenderer) {
        self.decide(Choice { renderer, gpu_ms: None, cpu_ms: None, why: "as the frames taken from an earlier export" });
    }

    /// Whether every frame so far is what its key says: none was made without a picture it needs,
    /// or on another compositor.
    pub(crate) fn sound(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.vector_failure.get().is_none() && !self.partial.load(Relaxed) && self.gpu_fallback_frames.load(Relaxed) == 0
    }

    /// [`describe_choice`] with the GPU adapter attached to a GPU project's job, so a log shows
    /// which device was measured. It describes the choice made at the start: a later fallback to
    /// the CPU is counted apart ([`Cx::timing`]).
    fn describe(&self, c: &Choice) -> String {
        let d = describe_choice(c);
        match self.job.accel {
            Some(a) if self.project.settings.gpu_acceleration => format!("{d}; attached GPU adapter: {}", a.name()),
            _ => d,
        }
    }

    /// The job's choice, once made.
    pub(crate) fn choice(&self) -> Option<Choice> {
        *self.choice.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The compositor frames render on: the choice, or the project's until it is made.
    pub(crate) fn backend(&self) -> crate::JobRenderer {
        self.choice().map_or_else(|| self.project_renderer(), |c| c.renderer)
    }

    pub fn comp(&self) -> Option<&Comp> {
        self.project.comp(self.job.comp)
    }

    pub(crate) fn av1_holds(&self) -> Option<&Arc<std::sync::atomic::AtomicU64>> {
        use effectcraft_project::render_queue::{CodecProfile, RateControlMode, WebmVideoCodec};

        let output = self.output;
        let displays = self.av1_displays.as_ref()?;
        let av1 = output.format == OutputFormat::Av1 || (output.format == OutputFormat::WebM && output.webm_codec == WebmVideoCodec::Av1);
        // A deep witness has a fallible per-lane reservation. Keep a
        // retained group's policy independent of temporary memory pressure.
        let stable = self.kept.get().is_none() || output.codec.profile == CodecProfile::Main;
        (av1 && stable && output.codec.rate_control == RateControlMode::Quality && output.keyint(self.settings.rate(self.comp()?).as_f64()) >= 3)
            .then_some(displays)
    }

    /// Whether the job's frames can read movie footage: a layer's, a nested comp's, a Media
    /// Replacement's, one an expression can reach, or the proxy this render shows for any of
    /// them. A movie decodes cheaply in time order only.
    pub(crate) fn draws_movies(&self) -> bool {
        let renderer = self.renderer_on(self.backend());
        let movie = |id: effectcraft_project::ItemId| {
            let shown = renderer.proxy_for(id).or_else(|| match &self.project.item(id)?.kind {
                effectcraft_project::ItemKind::Footage(f) => Some(f),
                _ => None,
            });
            shown.is_some_and(|f| f.has_video && f.kind == effectcraft_project::FootageKind::Video)
        };
        match self.project.pixel_reach(self.job.comp, &self.project.heard_layers()).items {
            Some(items) => items.into_iter().any(movie),
            None => self.project.items.keys().copied().any(movie),
        }
    }

    /// The renderer of the job's frames: the Render Settings' options, the job's accelerator
    /// and layer cache.
    #[cfg(test)]
    fn renderer(&self) -> Renderer<'_> {
        self.renderer_on(self.backend())
    }

    /// [`Cx::renderer`] on compositor `on`, with that compositor's layer cache.
    pub(crate) fn renderer_on(&self, on: crate::JobRenderer) -> Renderer<'_> {
        let s = self.job.settings;
        // The whole job renders on one compositor (the project's, or the faster one measured on
        // the first frames, #3335), not on whichever compositor Auto timed faster for each
        // frame: the CPU and GPU compositors differ slightly, so a per-frame choice made renders
        // differ within a render.
        let backend = match on {
            crate::JobRenderer::Gpu => Backend::Gpu,
            crate::JobRenderer::Cpu => Backend::Cpu,
        };
        let opts = RenderOpts {
            scale: self.comp().map(|c| s.effective_scale(c)).unwrap_or_else(|| s.resolution.clamp(0.01, 4.0)),
            motion_blur: s.motion_blur_override() != SwitchOverride::OffForAll,
            guides: s.guide_layers == CurrentOrOff::Current,
            draft: s.quality == RenderQuality::Draft,
            // Output renders always look through the comp's active camera.
            view: None,
            camera: None,
            backend,
            roi: None,
            nested_switches: self.job.nested_switches,
            draft_shadows: true,
            // OpenEXR keeps over-range values: no HDR compand / tone mapping on its frames.
            skip_hdr_step: self.job.output.format == effectcraft_project::render_queue::OutputFormat::ExrSequence,
            proxy: s.proxy_use,
        };
        let mut r = Renderer::new(&self.project, self.job.footage, opts);
        if self.job.options.strict_footage {
            r.vector_failure = Some(&self.vector_failure);
        }
        r.partial = Some(&self.partial);
        r.expr = match self.planned_expr.get() {
            Some(Some(host)) => Some(host.as_ref()),
            _ => self.job.expr,
        };
        r.accel = self.job.accel;
        r.gpu_export = on == crate::JobRenderer::Gpu;
        r.cache = Some(self.caches.of(on));
        // (a read that fails unnoticed may make a picture a one-off)
        r.job = self.job.options.strict_footage.then_some(self.number);
        if on == crate::JobRenderer::Cpu {
            r.effect_plan = self.effect_plan.as_ref();
            r.fuse_window_grades = self.window_grades;
        }
        r.object_matte_warning = self.job.options.object_matte_warning.or(Some(&self.object_matte_warning));
        r
    }

    /// Clip only the source intersection. The output can also contain transparent
    /// padding, which belongs after field weaving and before the first resize.
    fn clip_output(&self, r: &mut Renderer<'_>) -> Option<crop_window::Window> {
        let crop = &self.job.output.crop;
        if !self.clip_crop || !crop.enabled || r.opts.backend != Backend::Cpu || self.deferred() {
            return None;
        }
        let comp = self.comp()?;
        let (w, h) = self.job.settings.output_size(comp);
        let window = crop_window::Window::new((w, h), crop.edges(w, h, r.opts.scale), self.project.settings.bit_depth)?;
        r.clip_output(self.job.comp, window.source).then_some(window)
    }

    /// Only settled CPU jobs may borrow viewer pixels. Keep the Auto probe,
    /// per-frame profiling and strict export failures independent of cache warmth.
    fn preview(&self, r: &Renderer, t: Tick) -> Option<PreviewFrame> {
        let cache = self.previews?;
        if r.opts.backend != Backend::Cpu
            || !self.job.options.strict_footage
            || self.frame_times.is_some()
            || self.deferred()
            || self.choice()?.renderer != crate::JobRenderer::Cpu
            || !self.can_hold()
        {
            return None;
        }
        let hit = cache.get_for_export(r, self.job.comp, t)?;
        // An individual draw may still need its own packing or region fallback.
        // Keep this count separate from completed frames and packet replays.
        self.preview_lookups.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        log::debug!(target: "effectcraft_export", "Reused CPU preview at tick {}", t.0);
        Some(hit)
    }

    /// Gate deferred byte draws separately. If the renderer already
    /// produced a float image, use the same bounded conversion as Input::pack.
    fn packed_with<T>(
        &self,
        r: &Renderer,
        t: Tick,
        to: Pack,
        rows: impl FnOnce(&effectcraft_render::ByteRows<'_>) -> Option<T>,
        image: impl FnOnce(&Image, [f32; 3]) -> Option<T>,
    ) -> Result<T, Vec<u8>> {
        let _span = crate::sequence_census::span(self.png_census, "render_convert");
        let bg = match to {
            Pack::Over(bg) if r.opts.backend == Backend::Cpu && self.project.settings.bit_depth == BitDepth::Bpc8 => Some(bg),
            _ => None,
        };
        let consume = |pair: &effectcraft_render::ByteRows<'_>| if self.cpu_rows() && bg.is_some() { rows(pair) } else { None };
        if let Some(hit) = self.preview(r, t) {
            return hit.packed_with(to, consume);
        }
        r.comp_frame_cpu_packed_with_image(self.job.comp, t, to, consume, |img| image(img, bg?))
    }

    fn packed_region(&self, r: &Renderer, t: Tick, rect: PxRect, to: Pack) -> Vec<u8> {
        let _span = crate::sequence_census::span(self.png_census, "render_convert");
        self.preview(r, t).and_then(|hit| hit.packed_region(rect, to)).unwrap_or_else(|| r.comp_region_packed(self.job.comp, t, rect, to))
    }

    /// A frame at `t`, and whether the CPU rendered it because the GPU was lost meanwhile.
    async fn render_at(&self, r: &Renderer<'_>, t: Tick, clipped: bool) -> (Image, bool) {
        if !clipped && let Some(hit) = self.preview(r, t) {
            // Like the normal pass, retire a frame even on an attached but
            // idle accelerator. The caller records the empty source log.
            let _end = r.accel.map(effectcraft_render::passes::CpuFrameEnd);
            return (hit.expanded(), false);
        }
        // With deferred GPU readbacks (a browser worker) the frame renders in passes.
        effectcraft_render::passes::comp_frame_noting_gpu_loss(r, self.job.comp, t).await
    }

    /// Whether frames render in passes (an accelerator with deferred readbacks).
    pub fn deferred(&self) -> bool {
        effectcraft_render::passes::is_deferred(self.job.accel)
    }

    pub(crate) fn free_memory(&self) -> Option<u64> {
        let read = self.job.options.recent_free_memory.or(self.job.options.free_memory);
        *self.free.get_or_init(|| read.and_then(|read| read()))
    }

    /// Output frames `ks`, each mapped by `f` (encoding): rendered in parallel batches, or one
    /// by one in passes when readbacks are deferred ([`Cx::deferred`]).
    pub async fn frames<T: Send>(&self, comp: &Comp, ks: Vec<u64>, f: impl Fn(u64, Image) -> T + Sync + Send) -> Vec<T> {
        let t = Instant::now();
        let out = if self.deferred() {
            let mut out = Vec::with_capacity(ks.len());
            for k in ks {
                let img = self.frame_async(comp, k).await;
                out.push(f(k, img));
            }
            out
        } else {
            self.draw_nested(comp, &ks);
            self.render_frames(ks, |k, on| self.frame_on(comp, k, on), f)
        };
        self.phases.add(Stage::Render, t);
        out
    }

    /// Bypass the render/encode barrier only for an already settled GPU
    /// compositor. Auto probing and deferred readbacks stay in `frames`.
    pub(crate) fn overlap_stills<T: Send>(
        &self,
        comp: &Comp,
        ks: &[u64],
        output: crate::StillOutput,
        encode: impl Fn(u64, Image) -> T + Sync,
        publish: impl FnMut(u64, T) -> crate::Result<()>,
    ) -> Option<crate::Result<()>> {
        let accel = self.job.accel?;
        if self.sink.is_some() || self.deferred() || self.choice()?.renderer != crate::JobRenderer::Gpu || !accel.available() {
            return None;
        }
        let caps = self.inflight();
        let cap = caps.renders(true)?;
        if ks.len() <= cap || ks.len() > caps.window(cap) || rayon::current_num_threads() <= 1 {
            return None;
        }
        self.draw_nested(comp, ks);
        let render = |k| self.frame_on(comp, k, crate::JobRenderer::Gpu);
        let result = crate::sequence_encode::ordered(ks, cap, output, || accel.available(), render, encode, publish);
        if result.is_ok() {
            self.sequence_overlap.fetch_add(ks.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        Some(result)
    }

    /// Draw once the nested comps that several of the frames `ks`, about to render side by side,
    /// show alike.
    fn draw_nested(&self, comp: &Comp, ks: &[u64]) {
        let Some(on) = self.choice().map(|c| c.renderer).filter(|_| ks.len() > 1) else { return };
        let r = self.renderer_on(on);
        let times: Vec<Tick> = ks
            .iter()
            .flat_map(|k| match self.job.settings.sample(comp, *k) {
                FrameSample::Progressive(t) => [Some(t), None],
                FrameSample::Fields { first, second, .. } => [Some(first), Some(second)],
            })
            .flatten()
            .collect();
        r.prepare_effects(self.job.comp, &times);
        let shared = r.shared_nested(self.job.comp, &times);
        let draw = |i: u64| {
            if let Some(layer) = shared.get(i as usize) {
                r.draw_nested(self.job.comp, *layer);
            }
        };
        map_frames_while((0..shared.len() as u64).collect(), self.inflight(), || self.job.accel.is_none_or(|a| a.available()), draw, |_, ()| ());
    }

    /// A key of output frame `i`'s picture ([`Renderer::held_key`]; both fields' when it has
    /// two). `None`: not known, or the job is still choosing its compositor, which measures
    /// frames as they come. Neither is it known when a read may fail unnoticed (the picture may
    /// be a one-off), nor needed when the log times every frame.
    fn held_key(&self, comp: &Comp, i: u64) -> Option<u64> {
        if !self.job.options.strict_footage || self.frame_times.is_some() {
            return None;
        }
        let r = self.renderer_on(self.choice()?.renderer);
        match self.job.settings.sample(comp, i) {
            FrameSample::Progressive(t) => r.held_key(self.job.comp, t),
            FrameSample::Fields { first, second, .. } => {
                let (a, b) = (r.held_key(self.job.comp, first)?, r.held_key(self.job.comp, second)?);
                Some(effectcraft_render::cache::derive(a, b))
            }
        }
    }

    /// A bounded preflight hint for an encoder that independently checks
    /// the final packed pixels. Stop as soon as one sample is uncertain.
    pub(crate) fn one_movie_picture(&self, frames: u64, budget: std::time::Duration) -> bool {
        let start = Instant::now();
        let ready = || self.can_hold() && start.elapsed() < budget;
        if !(2..=600).contains(&frames) || self.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu) || !ready() {
            return false;
        }
        let Some(comp) = self.comp() else { return false };
        let Some(key) = self.held_key(comp, 0) else { return false };
        (1..frames).all(|i| ready() && self.held_key(comp, i) == Some(key)) && ready()
    }

    /// Until Auto chooses, held_key cannot group the first batch. A movie
    /// with just one distinct demand has no steady-state throughput to time.
    /// Use the CPU reference Auto would already draw and let the regular hold
    /// path recheck each key and propagate read logs. Never reuse hint pixels.
    fn settle_constant_movie(&self, comp: &Comp, ks: &[u64], budget: std::time::Duration) {
        if ks.is_empty()
            || self.choice().is_some()
            || !self.job.options.strict_footage
            || self.frame_times.is_some()
            || self.comp().is_none_or(|c| !std::ptr::eq(comp, c))
        {
            return;
        }
        let total = self.job.settings.frame_count(comp);
        // A short singleton normally draws no CPU reference. A long
        // singleton otherwise times both renderers on discarded frames.
        if (ks.len() == 1 && total < PROBE_MIN_JOB) || ks.iter().any(|&k| k >= total) {
            return;
        }
        if self.timed(Stage::Render, || self.one_av1_picture(total, budget)) {
            self.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: None, cpu_ms: None, why: "one picture throughout the movie" });
        }
    }

    /// The AV1 helper opens before the first movie batch chooses a renderer.
    /// Require a constant picture independently on every possible winner.
    /// The keys need not match across renderers: only the winner's frames
    /// are submitted, and the helper still checks every packed picture.
    /// Per-frame timings are fine since this preflight suppresses no draws.
    pub(crate) fn one_av1_picture(&self, frames: u64, budget: std::time::Duration) -> bool {
        use crate::JobRenderer::{Cpu, Gpu};

        let start = Instant::now();
        let ready = || self.can_hold() && start.elapsed() < budget;
        if !(2..=600).contains(&frames) || !self.job.options.strict_footage || !ready() {
            return false;
        }
        let Some(comp) = self.comp() else { return false };
        let constant = |on| {
            let renderer = self.renderer_on(on);
            let mut first = None;
            (0..frames).all(|i| {
                if !ready() {
                    return false;
                }
                let FrameSample::Progressive(t) = self.job.settings.sample(comp, i) else { return false };
                let Some(key) = renderer.held_key(self.job.comp, t) else { return false };
                *first.get_or_insert(key) == key
            })
        };
        let proven = match self.choice() {
            Some(c) => constant(c.renderer),
            // Even a short job can see the adapter retire before its first batch.
            None => constant(Cpu) && constant(Gpu),
        };
        proven && ready()
    }

    /// Count the final contiguous run only. A preceding uncertain or
    /// different picture remains a real input. Never use a key comparison
    /// alone as permission to publish a repeated picture.
    pub(crate) fn movie_tail(&self, frames: u64, budget: std::time::Duration) -> u64 {
        let start = Instant::now();
        let ready = || self.can_hold() && start.elapsed() < budget;
        if frames < 2 || self.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu) || !ready() {
            return 0;
        }
        let Some(comp) = self.comp() else { return 0 };
        let Some(key) = self.held_key(comp, frames - 1) else { return 0 };
        let mut held = 1;
        while held < frames.min(600) && ready() && self.held_key(comp, frames - 1 - held) == Some(key) {
            held += 1;
        }
        if held >= 2 && ready() { held } else { 0 }
    }

    /// The runs of consecutive frames of `ks` that show one picture, with its key.
    pub fn runs(&self, comp: &Comp, ks: &[u64]) -> Vec<(Option<u64>, Vec<u64>)> {
        use rayon::prelude::*;
        // Restrict this proof to render runs. Keep preflight, rate-control
        // hints and cross-edit identities on their existing paths.
        let cover = (self.covered_holds
            && self.job.options.strict_footage
            && self.frame_times.is_none()
            && self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu))
        .then(|| self.renderer_on(crate::JobRenderer::Cpu));
        let keys: Vec<_> = ks
            .par_iter()
            .map(|&k| {
                if let Some(r) = &cover
                    && let FrameSample::Progressive(t) = self.job.settings.sample(comp, k)
                    && let Some(key) = r.covered_hold_key(self.job.comp, t)
                {
                    return Some(key);
                }
                self.held_key(comp, k)
            })
            .collect();
        let mut runs: Vec<(Option<u64>, Vec<u64>)> = Vec::with_capacity(ks.len());
        for (k, key) in ks.iter().zip(keys) {
            match runs.last_mut() {
                Some((last, run)) if key.is_some() && *last == key => run.push(*k),
                _ => runs.push((key, vec![*k])),
            }
        }
        runs
    }

    /// Whether [`Cx::shared`] may draw frames in part.
    pub fn draws_parts(&self, comp: &Comp, w: u32, h: u32) -> bool {
        self.shared_renderer(comp, w, h, true).is_some()
    }

    /// Certified references and card patches rely on identical placement and output coordinates.
    fn part_renderer(&self, comp: &Comp, w: u32, h: u32) -> Option<Renderer<'_>> {
        self.shared_renderer(comp, w, h, false).map(|(r, _)| r)
    }

    /// Keep the damage walker unclipped so it sees the old and new
    /// footprints in the same space. Only the actual draw gets the clip.
    fn shared_renderer(&self, comp: &Comp, w: u32, h: u32, crops: bool) -> Option<(Renderer<'_>, Option<aperture::Aperture>)> {
        if !self.job.options.strict_footage {
            return None;
        }
        self.byte_renderer(comp, w, h, crops)
    }

    /// A fresh draw can pack its own pixels even if a footage failure could go
    /// unnoticed. Only the strict caller above can reuse a picture or ask for patches.
    fn byte_renderer(&self, comp: &Comp, w: u32, h: u32, crops: bool) -> Option<(Renderer<'_>, Option<aperture::Aperture>)> {
        let om = self.job.output;
        let scale = self.job.settings.effective_scale(comp);
        let on = self.choice()?.renderer;
        if self.frame_times.is_some()
            || self.deferred()
            || (on == crate::JobRenderer::Gpu && self.job.accel.is_some())
            || self.project.settings.bit_depth != BitDepth::Bpc8
            || (!om.format.is_movie() && om.output_bits() > 8)
            || om.resize.enabled
        {
            return None;
        }
        let canvas = effectcraft_render::frame_size(comp.width, comp.height, scale);
        if canvas == (w, h) && om.crop.edges(w, h, scale) == (0, 0, 0, 0) {
            return Some((self.renderer_on(on), None));
        }
        if !crops || !self.clip_crop || on != crate::JobRenderer::Cpu || self.settings.field_render != FieldRender::Off || !self.can_hold() {
            return None;
        }
        let view = self.aperture(comp)?;
        if view.size() != (w, h) || canvas != self.settings.output_size(comp) {
            return None;
        }
        // The same admission as a cold crop excludes external reads,
        // expressions and cross-layer effects before dismissing off-crop motion.
        self.clip_output(&mut self.renderer_on(on))?;
        Some((self.renderer_on(on), Some(view)))
    }

    /// One immutable picture for the entire interval. Both shared callers keep
    /// their packer fixed for the life of Held. No converted sample changes place.
    fn certified_picture<T: Picture>(&self, comp: &Comp, ks: &[u64], before: Option<&Last<T>>, renderer: &Renderer<'_>, input: T::Packing) -> Option<Last<T>> {
        if !self.can_hold() || !std::ptr::eq(comp, self.comp()?) || self.choice()?.renderer != crate::JobRenderer::Cpu {
            return None;
        }
        let first = *ks.first()?;
        let frame = *ks.last()?;
        let carry = before.filter(|b| b.proof == Some(Proof::Whole(self.number)));
        let reference = carry.map_or(first, |b| b.frame);
        if !crate::cert::Certifier::holds_batch(self, reference, ks) || !self.can_hold() {
            return None;
        }
        let (picture, files) = if let Some(previous) = carry {
            (Arc::clone(&previous.picture), previous.files.clone())
        } else {
            // Use the ordinary packed CPU draw and record even an empty
            // read set. A missing record cannot stand for an empty one.
            let FrameSample::Progressive(t) = self.job.settings.sample(comp, first) else { return None };
            let to = self.pack(comp, Channels::Rgb);
            let size = (comp.width, comp.height);
            let draw = |k, _| {
                let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
                self.drawn_noting(k, renderer, |r| {
                    self.packed_with(r, t, to, |rows| self.pack_rows::<T>(input, rows, size), |img, bg| T::from_byte_image(input, img, bg, size))
                })
            };
            let px = self.render_frames(vec![first], draw, |_, px| px.unwrap_or_else(|bytes| T::from_bytes(input, bytes, size))).pop()?;
            (Arc::new(px), self.kept.get().and_then(|kept| kept.files(first)))
        };
        if !self.can_hold() {
            return None;
        }
        if let Some(kept) = self.kept.get() {
            let record = files.as_ref()?;
            for &k in ks {
                kept.note(k, record.clone());
            }
        }
        let shared = ks.len() - usize::from(carry.is_none());
        log::debug!(target: "effectcraft_export", "certified CPU hold: reference={reference} first={first} last={frame} shared={shared}");
        let layout = (self.number, Channels::Rgb, comp.width, comp.height, input);
        Some(Last { layout, frame, proof: Some(Proof::Whole(self.number)), key: None, picture, files })
    }

    /// Output frames `ks`, `w` × `h`, drawn only where they share little with the frame before
    /// them: by packing their [`Cx::pixels`], or by `render` where nothing is known of how they
    /// are drawn. One frame of each run that shows one picture ([`Cx::runs`]) is made, and one that differs from the frame before in a part has that part drawn. `held` has the
    /// frames before `ks`.
    pub async fn shared<T: Picture>(
        &self,
        comp: &Comp,
        ks: Vec<u64>,
        held: &Held<T>,
        (channels, w, h): (Channels, u32, u32),
        input: T::Packing,
        render: impl AsyncFnOnce(Vec<u64>) -> Vec<T>,
    ) -> Vec<Arc<T>> {
        let t = Instant::now();
        if let Some(cache) = self.choice().and_then(|c| self.renderer_on(c.renderer).cache) {
            cache.next_batch();
        }
        let layout = (self.number, channels, w, h, input);
        let before = held
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .filter(|l| l.layout == layout && !matches!(l.proof, Some(Proof::Tiles(..))))
            .filter(|l| ks.first().is_some_and(|&first| l.frame.checked_add(1) == Some(first)));
        if self.damage_census && self.damage_bands {
            log::debug!(target: "effectcraft_export", "cpu_band_batch job={} frames={ks:?}", self.number);
        }
        let (plain, crop) = self.shared_renderer(comp, w, h, T::crop_patches(input)).unzip();
        let crop = crop.flatten();
        if crop.is_none()
            && held.certify
            && channels == Channels::Rgb
            && (w, h) == (comp.width, comp.height)
            && let Some(r) = &plain
            && let Some(last) = self.certified_picture(comp, &ks, before.as_ref(), r, input)
        {
            if self.png_census.is_some() {
                crate::sequence_census::emit(format_args!("draw mode=certified frames={} pixels=[]", ks.len()));
            }
            let out = vec![Arc::clone(&last.picture); ks.len()];
            *held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(last);
            self.phases.add(Stage::Render, t);
            return out;
        }
        let runs = self.runs(comp, &ks);
        // Each run's first frame, with what of it is new since the frame before.
        let looks = || held.looks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let renderer = plain.as_ref().filter(|_| looks().due());
        let time = |k: u64| match self.job.settings.sample(comp, k) {
            FrameSample::Progressive(t) => Some(t),
            FrameSample::Fields { .. } => None,
        };
        // A shared spatial adjustment can make the remaining damage local.
        // Plan before the damage walk, using the first two distinct demands.
        if let Some(r) = renderer.filter(|r| r.effect_plan.is_some())
            && let [(_, first), (_, second), ..] = runs.as_slice()
            && comp.layers.iter().any(|l| l.switches.adjustment)
            && let (Some(a), Some(b)) = (first.first().copied().and_then(time), second.first().copied().and_then(time))
        {
            r.prepare_effects(self.job.comp, &[a, b]);
        }
        let draw_regions = self.split_damage || self.damage_bands;
        let split = (draw_regions || self.damage_census) && crop.is_none() && w.is_multiple_of(2) && h.is_multiple_of(2) && T::crop_patches(input);
        // Rectangle keys are local to a project snapshot. If a caller
        // recycles a hold across jobs, the second transition in this batch
        // still needs its own bounds even after rejecting the first tail.
        let (owner, saved) = held.rects.get_or_init(|| (self.number, DrawnRects::default()));
        let local = (*owner != self.number).then(DrawnRects::default);
        let rects = local.as_ref().unwrap_or(saved);
        let damage = |i: usize| {
            let (Some((key, run)), Some(r)) = (runs.get(i), renderer) else { return (Damage::Whole, None) };
            let Some(first) = run.first() else { return (Damage::Nothing, None) };
            if i == 0 && before.is_none() {
                return (Damage::Whole, None);
            }
            if i == 0 && key.is_some() && before.as_ref().is_some_and(|b| b.key == *key) {
                return (Damage::Nothing, None);
            }
            // (frames may be left out: files that exist already)
            if i > 0 && runs[i - 1].1.last().is_none_or(|k| k + 1 != *first) {
                return (Damage::Whole, None);
            }
            let (Some(then), Some(now)) = (time(first - 1), time(*first)) else { return (Damage::Whole, None) };
            if split {
                let plan = r.damage_regions(self.job.comp, then, now, rects);
                let clips = plan.pair.map(Vec::from).or_else(|| if self.damage_bands { r.damage_bands(self.job.comp, &plan) } else { None });
                let damage = plan.damage;
                if self.damage_census {
                    let area = |r: PxRect| u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0);
                    let box_px = match damage {
                        Damage::Whole => u64::from(w) * u64::from(h),
                        Damage::Nothing => 0,
                        Damage::Rect(rect) => area(rect),
                    };
                    let planned_px = clips.as_ref().map_or(box_px, |parts| parts.iter().copied().map(area).sum());
                    if log::log_enabled!(target: "effectcraft_export", log::Level::Debug) {
                        let rects = plan.footprints.map(|list| list.into_iter().map(|r| [r.x0, r.y0, r.x1, r.y1]).collect::<Vec<_>>());
                        log::debug!(target: "effectcraft_export", "split_census job={} frame={first} box_px={box_px} planned_px={planned_px} size={w}x{h} rects={rects:?}", self.number);
                    }
                }
                let clips = clips.filter(|_| draw_regions);
                // A proved split can recover a transition beyond the usual
                // whole-frame cutoff. It still inherits the previous picture.
                if clips.is_some() && damage == Damage::Whole {
                    return (Damage::Rect(PxRect { x0: 0, y0: 0, x1: w, y1: h }), clips);
                }
                return (damage, clips);
            }
            let changed = r.damage(self.job.comp, then, now, rects);
            (crop.map_or(changed, |view| view.damage(changed)), None)
        };
        let new: Vec<_> = if renderer.is_some() {
            self.render_frames((0..runs.len() as u64).collect(), |i, _| damage(i as usize), |_, d| d)
        } else {
            let goes_on = |i: usize| i == 0 && runs[0].0.is_some() && before.as_ref().is_some_and(|b| b.key == runs[0].0);
            (0..runs.len()).map(|i| (if goes_on(i) { Damage::Nothing } else { Damage::Whole }, None)).collect()
        };
        if renderer.is_some() && runs.len() > 1 {
            looks().found(new.iter().any(|(d, _)| *d != Damage::Whole));
        }
        // What to draw: each run's first frame, or the part of it that is new.
        let draw: Vec<_> =
            runs.iter().zip(&new).filter(|(_, (d, _))| *d != Damage::Nothing).filter_map(|((_, run), plan)| Some((*run.first()?, plan))).collect();
        let ks_new: Vec<u64> = draw.iter().map(|(k, _)| *k).collect();
        let drawn: Vec<Option<Drawn<T>>> = if let (Some(r), Some(on)) = (&plain, self.choice().map(|c| c.renderer)) {
            self.draw_nested(comp, &ks_new);
            // (parts and whole frames side by side: one after the other would leave cores idle)
            let part_of = |k: u64| {
                draw.iter().find_map(|(first, (d, clips))| match d {
                    Damage::Rect(rect) if *first == k => Some((*rect, clips.as_deref())),
                    _ => None,
                })
            };
            let logged = |k: u64, draw: &dyn Fn(&Renderer) -> Drawn<Result<T, Vec<u8>>>| {
                let Some(log) = self.kept.get().map(|k| k.log()) else { return draw(r) };
                let px = {
                    let mut own = self.renderer_on(on);
                    own.reads = Some(&log);
                    draw(&own)
                };
                self.note_reads(k, Some(log));
                px
            };
            // Reuse the frame pool and its work stealing. Under a credit cap,
            // keep only one compositor live per admitted frame.
            let parallel = draw_regions && split && self.inflight().renders(true).is_none();
            let pixels = |k: u64, on| match part_of(k) {
                Some((rect, clips)) => {
                    let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
                    let t = time(k)?;
                    let source = crop.map_or(rect, |view| view.canvas(rect));
                    Some(logged(k, &|r| {
                        let pack = self.pack(comp, channels);
                        let Some(clips) = clips else { return Drawn::Part(rect, self.packed_region(r, t, source, pack)) };
                        let area = |r: PxRect| u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0);
                        log::debug!(target: "effectcraft_export", "split_damage frame={k} box_px={} drawn_px={} parallel={parallel} regions={}", area(rect), clips.iter().copied().map(area).sum::<u64>(), clips.len());
                        // Keep at most two compositors live even for four bands.
                        let batch = |slice: &[PxRect]| slice.iter().map(|&rect| (rect, self.packed_region(r, t, rect, pack))).collect::<Vec<_>>();
                        let parts = if parallel {
                            let (a, b) = clips.split_at(clips.len().div_ceil(2));
                            let (mut left, right) = rayon::join(|| batch(a), || batch(b));
                            left.extend(right);
                            left
                        } else {
                            batch(clips)
                        };
                        if self.damage_census {
                            log::debug!(target: "effectcraft_export", "cpu_regions job={} frame={k} count={} pixels={}", self.number, parts.len(), clips.iter().copied().map(area).sum::<u64>());
                        }
                        Drawn::Parts(parts)
                    }))
                }
                None => Some(match time(k) {
                    Some(t) => {
                        let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
                        logged(k, &|r| {
                            if let Some(view) = crop {
                                return Drawn::Whole(Err(self.packed_region(r, t, view.source, self.pack(comp, channels))));
                            }
                            Drawn::Whole(self.packed_with(
                                r,
                                t,
                                self.pack(comp, channels),
                                |rows| self.pack_rows::<T>(input, rows, (w, h)),
                                |img, bg| T::from_byte_image(input, img, bg, (w, h)),
                            ))
                        })
                    }
                    None => Drawn::Whole(Err(self.pixels(&self.frame_on(comp, k, on), comp, channels, w, h))),
                }),
            };
            let drawn = self.render_frames(ks_new, pixels, |_, px| {
                Some(match px? {
                    Drawn::Whole(frame) => Drawn::Whole(frame.unwrap_or_else(|bytes| T::from_bytes(input, bytes, (w, h)))),
                    Drawn::Part(rect, bytes) => Drawn::Part(rect, bytes),
                    Drawn::Parts(parts) => Drawn::Parts(parts),
                })
            });
            self.phases.add(Stage::Render, t);
            drawn
        } else {
            self.phases.add(Stage::Render, t);
            render(ks_new).await.into_iter().map(|picture| Some(Drawn::Whole(picture))).collect()
        };
        if self.png_census.is_some() {
            let mode = if renderer.is_some() {
                "checked"
            } else if plain.is_some() {
                "backoff"
            } else {
                "unavailable"
            };
            let area = |r: &PxRect| u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0);
            let pixels: Vec<_> = draw
                .iter()
                .zip(&drawn)
                .filter_map(|((k, _), result)| {
                    let count = match result.as_ref()? {
                        Drawn::Whole(_) => u64::from(w) * u64::from(h),
                        Drawn::Part(rect, _) => area(rect),
                        Drawn::Parts(parts) => parts.iter().map(|(rect, _)| area(rect)).sum(),
                    };
                    Some((*k, count))
                })
                .collect();
            crate::sequence_census::emit(format_args!("draw mode={mode} frames={} pixels={pixels:?}", ks.len()));
        }
        let mut drawn = drawn.into_iter();
        let mut history = T::History::default();
        let (mut last, files) = before.map(|b| (b.picture, b.files)).unzip();
        let mut files = files.flatten();
        let mut out = Vec::with_capacity(ks.len());
        for ((_, run), (new, _)) in runs.iter().zip(&new) {
            if *new != Damage::Nothing {
                last = match (drawn.next().flatten(), last) {
                    (Some(Drawn::Whole(picture)), _) => Some(Arc::new(picture)),
                    (Some(part), Some(last)) if part.unchanged(&last, w, h) => {
                        history = T::History::default();
                        Some(last)
                    }
                    (Some(Drawn::Parts(parts)), Some(last)) => {
                        history = T::History::default();
                        last.patched_parts(parts, w).map(Arc::new)
                    }
                    (Some(Drawn::Part(rect, part)), Some(last)) => run.first().and_then(|&k| last.patch_frame(part, rect, (w, h), k, &mut history)),
                    _ => None,
                };
            }
            // A held run can contain gaps in the requested frame indices.
            if !matches!(new, Damage::Rect(_)) || run.len() != 1 || last.is_none() {
                history = T::History::default();
            }
            if let (Some(kept), Some(first)) = (self.kept.get(), run.first()) {
                // A frame shown again or drawn in part is made of the one before, too.
                files = match (new, kept.files(*first), files) {
                    (Damage::Nothing, _, before) => before,
                    (Damage::Rect(_), Some(mut part), Some(before)) => {
                        part.extend(&before);
                        Some(part)
                    }
                    (Damage::Whole, whole, _) => whole,
                    _ => None,
                };
                for (k, files) in run.iter().zip(std::iter::repeat(&files)) {
                    match files {
                        Some(files) => kept.note(*k, files.clone()),
                        None => kept.forget(*k),
                    }
                }
            }
            out.extend(run.iter().filter_map(|_| last.clone()));
        }
        if let (Some(picture), Some(frame), Some((key, _))) = (last, ks.last(), runs.last()) {
            *held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Last { layout, frame: *frame, proof: None, key: *key, picture, files });
        }
        out
    }

    /// `render` then `encode` over the frames `ks` on the job's compositor, results in `ks`
    /// order. The first call of a job that still has to choose its compositor measures both on
    /// its first frames ([`Cx::probe`]) and keeps the faster one's.
    fn render_frames<I: Send, T: Send>(
        &self,
        ks: Vec<u64>,
        render: impl Fn(u64, crate::JobRenderer) -> I + Sync + Send,
        encode: impl Fn(u64, I) -> T + Sync + Send,
    ) -> Vec<T> {
        self.render_frames_by(ks, render, encode, None, |ks, _, whole| whole(ks))
    }

    /// [`Cx::render_frames`] with the frames that are not measured drawn by `draw`, which is given
    /// them, their compositor and the usual way to draw them.
    fn render_frames_by<I: Send, T: Send>(
        &self,
        ks: Vec<u64>,
        render: impl Fn(u64, crate::JobRenderer) -> I + Sync + Send,
        encode: impl Fn(u64, I) -> T + Sync + Send,
        agrees: Option<Agreement<'_, I>>,
        draw: impl FnOnce(Vec<u64>, crate::JobRenderer, &dyn Fn(Vec<u64>) -> Vec<T>) -> Vec<T>,
    ) -> Vec<T> {
        use rayon::prelude::*;
        let probed = self.probe(&ks, &render, agrees);
        // The GPU cap is for the GPU's memory: once it has stopped for good, frames render on the
        // CPU, in parallel or under the CPU cap (#1615), which holds throughout.
        let gpu_live = || self.job.accel.is_none_or(|a| a.available());
        let on = self.backend();
        let whole = |ks| map_frames_while(ks, self.inflight(), gpu_live, |k| render(k, on), &encode);
        if probed.is_empty() {
            return draw(ks, on, &whole);
        }
        let rest: Vec<u64> = ks.iter().copied().filter(|k| !probed.iter().any(|(p, _)| p == k)).collect();
        let mut done: Vec<(u64, T)> = probed.into_par_iter().map(|(k, i)| (k, encode(k, i))).collect();
        done.extend(rest.iter().copied().zip(draw(rest.clone(), on, &whole)));
        // Back in `ks` order.
        let mut out = Vec::with_capacity(ks.len());
        for k in &ks {
            if let Some(i) = done.iter().position(|(d, _)| d == k) {
                out.push(done.swap_remove(i).1);
            }
        }
        out
    }

    /// Choose the job's compositor by timing both on the first frames of `ks` (#3335), as the
    /// viewer's Auto does per comp: frame 0 warms each up (layer cache misses, uploads, kernel
    /// builds) untimed, then the GPU renders the next [`PROBE_FRAMES`] under its in-flight cap
    /// and the CPU up to [`PROBE_CPU_FRAMES`] after them in parallel (its throughput). The CPU
    /// may render more frames at once in the job than here, so the measurement leans towards
    /// the GPU, as the margin of [`pick_renderer`] does: the CPU is chosen only when clearly
    /// faster. Returns
    /// the selected trial's frames. Short packed movie batches only compare
    /// their first picture. A fixed choice needs no trial.
    fn probe<I: Send>(&self, ks: &[u64], render: &(impl Fn(u64, crate::JobRenderer) -> I + Sync + Send), agrees: Option<Agreement<'_, I>>) -> Vec<(u64, I)> {
        if self.choice().is_some() {
            return vec![];
        }
        // Nothing will be emitted for a skipped batch, so a later batch can still measure.
        if ks.is_empty() {
            return vec![];
        }
        // A retired adapter cannot recover. Avoid both timing its CPU
        // fallback and labelling a short software export as GPU output.
        if !self.job.accel.is_some_and(|a| a.available()) {
            self.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: None, cpu_ms: None, why: "GPU unavailable before first frame" });
            return vec![];
        }
        let total = self.comp().map_or(0, |c| self.job.settings.frame_count(c));
        let short = total < PROBE_MIN_JOB;
        if short && agrees.is_some() && ks.len() == 1 {
            // A third draw to recover the selected picture would exceed the
            // cost of simply emitting the CPU reference for this short job.
            self.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: None, cpu_ms: None, why: "single-slot short movie uses CPU reference" });
            return vec![];
        }
        if short && agrees.is_none() {
            self.decide(Choice { renderer: crate::JobRenderer::Gpu, gpu_ms: None, cpu_ms: None, why: "the project's renderer (too few frames to measure)" });
            return vec![];
        }
        // A resumed sequence can have only one or two missing frames in its first batch.
        // Settle before emitting them: measuring a later batch could otherwise switch to the
        // CPU after GPU pixels have already been written, including across output modules.
        // The warm-up index occurs in both trials. A CPU read log cannot
        // certify GPU pixels, even when both pictures look identical.
        let kept = self.kept.get();
        let render = |k, on| match kept {
            Some(cache) => cache.probe_draw(k, || render(k, on)),
            None => (render(k, on), None),
        };
        let n = PROBE_FRAMES.min(ks.len().saturating_sub(1) / 2);
        if n == 0 && !short {
            // A memory-limited window (or a resumed sequence) can hand over one or two
            // frames of a long job. Measure sequentially on each compositor within the cap
            // rather than settling on the GPU unmeasured: the first frame warms up untimed,
            // then other frames of the comp are timed (the same frame again would hit the
            // layer cache and time only the compositing of cached buffers). Those frames are
            // discarded, so they need not be in `ks`. Sequential CPU timing understates its
            // parallel throughput, so the CPU still wins only when clearly faster per frame.
            let first = ks[0];
            let timed: Vec<u64> = (first + 1..total).chain((0..first).rev()).take(PROBE_FRAMES).collect();
            let logged = || self.frame_times.as_ref().map_or(0, |ft| ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len());
            let log0 = logged();
            let times = if let Some(compare) = agrees.as_ref().filter(|_| ks.len() == 2) {
                paired_probe(first, &timed, |k, on| render(k, on).0, compare.matches)
            } else if agrees.as_ref().is_some_and(|check| !check.sequential(|on| render(first, on).0)) {
                None
            } else {
                let measure = |on: crate::JobRenderer| {
                    if agrees.is_none() {
                        drop(render(first, on));
                    }
                    let t0 = Instant::now();
                    for &k in &timed {
                        drop(render(k, on));
                    }
                    t0.elapsed().as_secs_f64() * 1e3 / timed.len().max(1) as f64
                };
                Some((measure(crate::JobRenderer::Gpu), measure(crate::JobRenderer::Cpu)))
            };
            if let Some(ft) = &self.frame_times {
                let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                v.truncate(log0);
            }
            let Some((gpu_ms, cpu_ms)) = times else {
                self.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: None, cpu_ms: None, why: "GPU trial could not establish CPU parity" });
                return vec![];
            };
            let gpu_ms = self.job.accel.is_some_and(|a| a.available()).then_some(gpu_ms);
            let renderer = pick_renderer(gpu_ms, Some(cpu_ms));
            self.decide(Choice { renderer, gpu_ms, cpu_ms: Some(cpu_ms), why: "measured on the first frame (memory-limited window)" });
            return vec![];
        }
        let (Some(&first), Some(gpu_ks), Some(cpu_ks)) = (ks.first(), ks.get(1..1 + n), ks.get(1 + n..ks.len().min(1 + n + PROBE_CPU_FRAMES))) else {
            return vec![];
        };
        let logged = || self.frame_times.as_ref().map_or(0, |ft| ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len());
        let cpu_cap = self.inflight().cpu;
        let timed = |on: crate::JobRenderer, frames: &[u64]| {
            let warm = render(first, on);
            if short {
                return (vec![(first, warm)], None);
            }
            // The GPU's frames in flight settle with its warm-up frame (Auto measures it).
            // The CPU's frames are held to what the job would render at once on it, from the
            // GPU frames just measured (#1615): uncapped, they could exhaust RAM here already.
            let caps = match on {
                crate::JobRenderer::Gpu => Inflight { gpu: Some(self.gpu_inflight(None)), cpu: cpu_cap },
                crate::JobRenderer::Cpu => Inflight { gpu: None, cpu: cpu_cap.or_else(|| self.auto_cpu_frames()) },
            };
            let t0 = Instant::now();
            let gpu_live = || on == crate::JobRenderer::Cpu || self.job.accel.is_some_and(|a| a.available());
            let items = map_frames_while(frames.to_vec(), caps, gpu_live, |k| render(k, on), |k, i| (k, i));
            let ms = t0.elapsed().as_secs_f64() * 1e3 / frames.len().max(1) as f64;
            (std::iter::once((first, warm)).chain(items).collect::<Vec<_>>(), Some(ms))
        };
        let log0 = logged();
        let (gpu, gpu_ms) = timed(crate::JobRenderer::Gpu, gpu_ks);
        let log1 = logged();
        let (cpu, cpu_ms) = timed(crate::JobRenderer::Cpu, cpu_ks);
        // A GPU that stopped meanwhile rendered its frames on the CPU: it is no choice.
        let live = self.job.accel.is_some_and(|a| a.available());
        let gpu_ms = gpu_ms.filter(|_| live);
        let preferred = pick_renderer(gpu_ms, cpu_ms);
        let (renderer, why) = if !live {
            (crate::JobRenderer::Cpu, "GPU unavailable after warm-up")
        } else if preferred == crate::JobRenderer::Gpu
            && let Some(compare) = agrees
            && !matches!((gpu.first(), cpu.first()), (Some((g, (x, _))), Some((c, (y, _)))) if g == c && (compare.matches)(x, y))
        {
            (crate::JobRenderer::Cpu, "GPU warm-up differs from CPU output")
        } else if short {
            (preferred, "first movie picture compared with CPU output")
        } else {
            (preferred, "measured on the first frames")
        };
        // The per-frame log keeps the kept frames' times only.
        if let Some(ft) = &self.frame_times {
            let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (a, b) = if renderer == crate::JobRenderer::Gpu { (log1, v.len()) } else { (log0, log1) };
            if a <= b && b <= v.len() {
                v.drain(a..b);
            }
        }
        self.decide(Choice { renderer, gpu_ms, cpu_ms, why });
        let selected = if renderer == crate::JobRenderer::Gpu { gpu } else { cpu };
        selected
            .into_iter()
            .map(|(k, (picture, files))| {
                if let Some(cache) = kept {
                    match files {
                        Some(files) => cache.note(k, files),
                        None => cache.forget(k),
                    }
                }
                (k, picture)
            })
            .collect()
    }

    /// [`Cx::frames`] for `ks` while `encode` runs beside them on `beside`'s threads, so the
    /// render threads don't wait for the (largely sequential) encoder of the previous batch.
    /// With deferred readbacks, or where no encode thread could be started, `encode` runs first.
    #[cfg(test)]
    pub async fn frames_beside<T: Send, A: Send>(
        &self,
        beside: &Beside,
        comp: &Comp,
        ks: Vec<u64>,
        f: impl Fn(u64, Image) -> T + Sync + Send,
        encode: impl FnOnce() -> A + Send,
    ) -> crate::Result<(A, Vec<T>)> {
        self.beside(beside, self.frames(comp, ks, f), encode).await
    }

    /// Run `encode` on `beside`'s threads while `frames` renders the next batch. With deferred
    /// readbacks, or where no encode thread could be started, `encode` runs first.
    pub async fn beside<T: Send, A: Send>(
        &self,
        beside: &Beside,
        frames: impl std::future::Future<Output = T>,
        encode: impl FnOnce() -> A + Send,
    ) -> crate::Result<(A, T)> {
        match &beside.0 {
            Some(pools) if !self.deferred() => {
                let mut done = None;
                let frames = pools.encode.in_place_scope(|s| {
                    s.spawn(|_| done = Some(catch_encode(encode)));
                    effectcraft_render::passes::block_on(frames)
                });
                let result = done.ok_or_else(|| crate::ExportError::Encode("the encoder stopped unexpectedly".into()))?;
                Ok((result?, frames))
            }
            _ => Ok((catch_encode(encode)?, frames.await)),
        }
    }

    /// GPU frames rendered at once (#879), decided once per batch: with a GPU accelerator every
    /// frame in flight holds its own working textures, so a whole batch rendered at once can
    /// exhaust VRAM (or shared memory, which crashes instead of falling back). `None` when the
    /// frames render on the CPU: no accelerator, a Software Only project, or a job that chose
    /// the CPU's compositor (#3335), whose frames render in parallel.
    fn gpu_cap(&self) -> Option<usize> {
        (self.job.accel.is_some() && self.backend() == crate::JobRenderer::Gpu).then(|| self.gpu_inflight(None))
    }

    fn gpu_memory(&self) -> GpuMemory {
        let measured = self.job.accel.and_then(|a| a.frame_memory());
        if measured.is_none()
            && let Some(m) = self.shared_estimate()
        {
            return GpuMemory::Shared(m);
        }
        GpuMemory::Allocator(measured)
    }

    // Use the original render canvas even when the encoder sees a tiny crop.
    // The host shares recent OS readings across jobs. The initial admission
    // snapshot can be stale by the time an effect-heavy frame arrives.
    fn shared_estimate(&self) -> Option<FrameMemory> {
        let canvas = self.job.settings.output_size(self.comp()?);
        let mut m = self.job.accel?.shared_frame_estimate(canvas)?;
        let read = self.job.options.recent_free_memory.or(self.job.options.free_memory);
        let free = read.and_then(|read| read()).unwrap_or(0);
        m.budget = m.budget.min(m.peak.saturating_add(free / 2));
        Some(m)
    }

    fn resolve_gpu_limit(&self, snapshot: Option<GpuMemory>) -> Option<GpuLimit> {
        let env = std::env::var(GPU_INFLIGHT_ENV).ok();
        if let Some((frames, reason)) = resolve_gpu_frames(env.as_deref(), self.job.options.gpu_frames, None) {
            return Some(GpuLimit { frames, reason, estimated: false });
        }
        if !self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let m = match snapshot.unwrap_or_else(|| self.gpu_memory()) {
            GpuMemory::Allocator(measured) => {
                return resolve_gpu_frames(None, None, Some(measured)).map(|(frames, reason)| GpuLimit { frames, reason, estimated: false });
            }
            GpuMemory::Shared(m) => m,
        };
        // No allocator back-pressure on this path. Limit speculative
        // recording to one extra frame, even if three appear affordable.
        let frames = auto_gpu_frames(Some(m)).min(2);
        let reason = if m.frame == u64::MAX {
            "Auto: no reliable shared memory estimate".into()
        } else {
            let available = m.budget.saturating_sub(m.peak).saturating_sub(m.reserve);
            format!("Auto: shared memory estimate, {} MiB per frame, {} MiB available after reserves", m.frame >> 20, available >> 20)
        };
        Some(GpuLimit { frames, reason, estimated: true })
    }

    /// Keep settings and allocator measurements stable. Revisit estimates
    /// between batches so later cuts or host pressure can reduce overlap.
    fn gpu_inflight(&self, snapshot: Option<GpuMemory>) -> usize {
        let lock = || self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(limit) = &*lock()
            && !limit.estimated
        {
            return limit.frames;
        }
        // No GPU, allocator or system query under the render log lock.
        let Some(limit) = self.resolve_gpu_limit(snapshot) else { return GPU_INFLIGHT_DEFAULT };
        let mut slot = lock();
        if let Some(previous) = &*slot
            && !previous.estimated
        {
            return previous.frames;
        }
        let frames = limit.frames;
        if slot.as_ref().is_none_or(|previous| previous.frames != frames) {
            log::info!(target: "effectcraft_export", "{}: {frames} GPU frame(s) at once ({})", self.job.options.label, limit.reason);
        }
        *slot = Some(limit);
        frames
    }

    /// The GPU and CPU frames-in-flight caps every frame loop shares (#1615).
    fn inflight(&self) -> Inflight {
        Inflight { gpu: self.gpu_cap(), cpu: self.cpu_cap() }
    }

    /// CPU frames in flight (#1615): `EFFECTCRAFT_CPU_INFLIGHT`, else Auto's
    /// ([`Cx::auto_cpu_frames`]) while the job renders on the CPU (it chose the CPU's
    /// compositor, or the GPU stopped for good). `None`: not capped.
    pub(crate) fn cpu_cap(&self) -> Option<usize> {
        if let Some(n) = cpu_inflight(std::env::var(CPU_INFLIGHT_ENV).ok().as_deref()) {
            return Some(n);
        }
        let on_cpu = self.backend() == crate::JobRenderer::Cpu || self.job.accel.is_some_and(|a| !a.available());
        if on_cpu { self.auto_cpu_frames() } else { None }
    }

    /// Auto's CPU frames in flight ([`auto_cpu_frames`]), settled once per job from the working
    /// memory a GPU frame measured and the memory the system has free
    /// ([`crate::JobOptions::free_memory`]). `None` (not capped, as before #1615) until a GPU
    /// frame has rendered, and in a job that never renders one (a Software Rendering project):
    /// there is no per-frame estimate then.
    fn auto_cpu_frames(&self) -> Option<usize> {
        if let Some(n) = *self.cpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return n;
        }
        if !self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        // Read outside the lock: the allocator report walks every allocation, and reading the
        // system's memory can take a second (PowerShell on Windows).
        let frame = self.job.accel.and_then(|a| a.frame_memory()).map(|m| m.frame);
        // Read now, not the sample taken for batch admission before the job's caches, batch
        // and footage took their memory.
        let free = self.job.options.free_memory.and_then(|read| read());
        let n = auto_cpu_frames(frame, free, rayon::current_num_threads());
        let mut slot = self.cpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot.get_or_insert_with(|| {
            let mib = |b: Option<u64>| b.map_or_else(|| "unknown".to_string(), |b| format!("{} MiB", b >> 20));
            let (frame, free) = (mib(frame), mib(free));
            let label = &self.job.options.label;
            match n {
                Some(n) => log::info!(target: "effectcraft_export", "{label}: {n} CPU frame(s) at once (Auto: {frame} per frame on the GPU, {free} free)"),
                None => log::info!(target: "effectcraft_export", "{label}: CPU frames not capped (Auto: {frame} per frame on the GPU, {free} free)"),
            }
            n
        })
    }

    /// Output frame `i`: sampled (fields, pulldown), at the colour depth, cropped and resized.
    #[cfg(test)]
    pub fn frame(&self, comp: &Comp, i: u64) -> Image {
        self.frame_on(comp, i, self.backend())
    }

    /// [`Cx::frame`] on compositor `on`.
    fn frame_on(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> Image {
        effectcraft_render::passes::block_on(self.frame_async_on(comp, i, on))
    }

    /// [`Cx::frame`] as a future (deferred readbacks: the frame renders in passes).
    pub async fn frame_async(&self, comp: &Comp, i: u64) -> Image {
        self.frame_async_on(comp, i, self.backend()).await
    }

    async fn frame_async_on(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> Image {
        let _span = crate::sequence_census::span(self.png_census, "render");
        let t0 = Instant::now();
        let img = self.render_sample(comp, i, on).await.finish(self);
        if let Some(ft) = &self.frame_times {
            ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((i, t0.elapsed().as_secs_f64()));
        }
        img
    }

    /// Aspect lock uses the padded crop on the original render grid.
    fn visible_size(&self, comp: &Comp) -> (u32, u32) {
        let (w, h) = self.job.settings.output_size(comp);
        self.job.output.frame_size(w, h, self.output_scale())
    }

    /// Keep field weaving and dependency accounting common to both output paths.
    async fn render_sample(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> Sample {
        let (img, clipped) = self.render_region(comp, i, on).await;
        if clipped { Sample::Cropped { img, visible: self.visible_size(comp) } } else { Sample::Full(img) }
    }

    /// Return the woven source and whether the crop is already applied.
    /// Ladder outputs must branch here, before the leader's resize.
    async fn render_region(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> (Image, bool) {
        match self.render_window(comp, i, on).await {
            (img, Some(window)) => (window.finish(img), true),
            (img, None) => (img, false),
        }
    }

    /// Weave in source coordinates. A plane writer can consume the compact
    /// image before the transparent margins are materialized.
    async fn render_window(&self, comp: &Comp, i: u64, on: crate::JobRenderer) -> (Image, Option<crop_window::Window>) {
        let gpu = on == crate::JobRenderer::Gpu && self.job.accel.is_some();
        let log = self.kept.get().map(|k| k.log());
        let mut r = self.renderer_on(on);
        if let Some(Some(decoders)) = self.gop_decoders.get() {
            r.footage = decoders.source(i, self.job.footage);
        }
        r.reads = log.as_ref();
        let region = self.clip_output(&mut r);
        let draw = |t| self.render_at(&r, t, region.is_some());
        let (img, lost) = match self.job.settings.sample(comp, i) {
            FrameSample::Progressive(t) => draw(t).await,
            FrameSample::Fields { first, second, upper_first } => {
                let (a, lost) = draw(first).await;
                if second == first {
                    (a, lost)
                } else {
                    let (b, lost_b) = draw(second).await;
                    // Preserve the source row's field even when the first
                    // retained row is the second field's local row zero.
                    let odd_top = region.is_some_and(|window| !window.source.y0.is_multiple_of(2));
                    (interleave(a, &b, upper_first ^ odd_top), lost || lost_b)
                }
            }
        };
        self.note_reads(i, log);
        if gpu {
            self.gpu_rendered.store(true, std::sync::atomic::Ordering::Relaxed);
        }

        // Counted as the frame was rendered; a probe that picks the CPU drops its GPU frames
        let chose_gpu = self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Gpu);
        if lost && chose_gpu {
            self.gpu_fallback_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let region = region.filter(|window| window.matches(&img));
        (img, region)
    }

    /// Output frame `i` was drawn from the files of `log`.
    fn note_reads(&self, i: u64, log: Option<ReadLog>) {
        if let (Some(kept), Some(log)) = (self.kept.get(), log) {
            kept.note(i, log.into_files());
        }
    }

    /// Whether the job's frames can come from the accelerator as an encoder's 4:2:0 planes at
    /// `w`×`h`: they need nothing done after the render (progressive, no crop or resize, rendered
    /// at exactly `w`×`h`), and waiting for the device is possible.
    fn takes_planes(&self, comp: &Comp, (w, h): (u32, u32)) -> bool {
        let om = self.job.output;
        let scale = self.job.settings.effective_scale(comp);
        let size = |n: u32| ((n as f64 * scale).round() as u32).max(1);
        !self.deferred()
            && self.job.settings.field_render == FieldRender::Off
            && !om.resize.enabled
            && (size(comp.width), size(comp.height)) == (w, h)
            && om.crop.edges(w, h, scale) == (0, 0, 0, 0)
    }

    /// The semiplanar probe uses 24 pixels per row and complete 2x2 cells.
    /// A resize override alone must never opt other ratios into borrowing.
    pub(crate) fn surface_lease(&self, size: (u32, u32), bits: u8, setting: Option<&std::ffi::OsStr>) -> bool {
        match GpuResize::setting(setting) {
            GpuResize::Off => return false,
            GpuResize::Explicit => return true,
            GpuResize::Half => {}
        }
        let depth = self.project.settings.bit_depth;
        let format = match bits {
            8 => SurfaceFormat::Nv12 { dither: depth != BitDepth::Bpc8 },
            10 if depth != BitDepth::Bpc8 => SurfaceFormat::P010Le,
            _ => return false,
        };
        let (Some(comp), Some(accel)) = (self.comp(), self.job.accel) else { return false };
        let scale = self.job.settings.effective_scale(comp);
        let source = effectcraft_render::frame_size(comp.width, comp.height, scale);
        self.backend() == crate::JobRenderer::Gpu
            && size.0.is_multiple_of(8)
            && GpuResize::Half.allows(source, size)
            && self
                .packed_resize(comp, size, PlaneSource::Surface(format))
                .is_some_and(|pack| pack.surface == Some(format) && accel.available() && accel.probe_half_surface(format, pack.resize))
    }

    /// A resized picture must match the visible frame exactly. A codec-rounded
    /// size is padding, not an instruction to stretch the image.
    fn packed_resize(&self, comp: &Comp, size: (u32, u32), source: PlaneSource) -> Option<ResizePacking> {
        let om = self.job.output;
        // Persisted frame keys do not identify the device filter.
        if !om.resize.enabled
            || self.deferred()
            || self.job.settings.field_render != FieldRender::Off
            || om.channels != Channels::Rgb
            || self.job.accel.is_none()
            || self.kept.get().is_some()
        {
            return None;
        }
        let scale = self.job.settings.effective_scale(comp);
        let (w, h) = effectcraft_render::frame_size(comp.width, comp.height, scale);
        let surface = match source {
            PlaneSource::Surface(format) if self.gpu_fused_resize.allows((w, h), size) => {
                let alignment = if format == SurfaceFormat::P010Le { 2 } else { 4 };
                (size.1.is_multiple_of(2) && size.0.is_multiple_of(alignment)).then_some(format)
            }
            _ => None,
        };
        // Each planar row can pad its last word independently. In particular
        // an even NV12 width can end halfway through a storage word.
        let planar = self.gpu_planar_resize.allows((w, h), size).then(|| match source.planar() {
            PlaneSource::Rgb8(to) => Conversion420::Rgb8(Yuv420 { dither: self.project.settings.bit_depth != BitDepth::Bpc8, ..to }),
            _ => Conversion420::Main10,
        });
        if surface.is_none() && planar.is_none() {
            return None;
        }
        let resize = SurfaceResize { size, quality: om.resize.quality };
        (resize.supported((w, h)) && om.crop.edges(w, h, scale) == (0, 0, 0, 0) && om.frame_size(w, h, scale) == size).then_some(ResizePacking {
            resize,
            surface,
            planar,
        })
    }

    fn takes_picture(&self, comp: &Comp, size: (u32, u32), source: PlaneSource) -> bool {
        self.takes_planes(comp, size) || self.packed_resize(comp, size, source).is_some()
    }

    /// Keep persistent Main10 encodes on the existing CPU conversion. Their key
    /// does not distinguish the rounding at a GPU half-code boundary.
    fn plane_source(&self, input: Input) -> Option<PlaneSource> {
        if let Input::Surface { format, lease: true } = input
            && self.kept.get().is_none()
            && self.job.accel.is_some()
            && (format != SurfaceFormat::P010Le || self.project.settings.bit_depth != BitDepth::Bpc8)
        {
            return Some(PlaneSource::Surface(format));
        }
        match input.planar() {
            Input::Yuv420(to) => Some(PlaneSource::Rgb8(to)),
            Input::Main10 { .. } if self.project.settings.bit_depth != BitDepth::Bpc8 && self.kept.get().is_none() && self.job.accel.is_some() => {
                Some(PlaneSource::Main10)
            }
            _ => None,
        }
    }

    /// Start output frame `i` as the encoder's 4:2:0 planes at `size`, rendered and converted by
    /// the accelerator. A decline takes the normal render and CPU conversion path.
    fn start_yuv420(&self, comp: &Comp, i: u64, size: (u32, u32), source: PlaneSource, on: crate::JobRenderer) -> Option<PendingPicture<'_>> {
        let FrameSample::Progressive(t) = self.job.settings.sample(comp, i) else { return None };
        if !self.takes_planes(comp, size) {
            // Retry only at the requested output size. A transient slot can
            // keep the filter on the device even when both leases are pinned.
            let ResizePacking { resize, surface, planar } = self.packed_resize(comp, size, source)?;
            let r = self.renderer_on(on);
            let accel = r.active_accel()?;
            if let Some(format) = surface {
                if let Some(lease) = accel.comp_frame_resized_surface(&r, self.job.comp, t, comp.background, format, resize) {
                    return Some(PendingPicture::Mapped(lease));
                }
                if let Some(copy) = accel.comp_frame_resized_surface_copy(&r, self.job.comp, t, comp.background, format, resize) {
                    return Some(PendingPicture::SurfaceCopy(copy));
                }
            }
            // A declined lease or copy can still use the separately probed
            // planar pipeline. Do not retry a submitted but malformed map.
            return accel.comp_frame_resized_yuv420(&r, self.job.comp, t, comp.background, planar?, resize).map(PendingPicture::Planar);
        }
        let r = self.renderer_on(on);
        let accel = r.active_accel()?;
        if let PlaneSource::Surface(format) = source {
            if let Some(surface) = accel.comp_frame_surface(&r, self.job.comp, t, comp.background, format) {
                return Some(PendingPicture::Mapped(surface));
            }
            if let Some(bytes) = accel.comp_frame_surface_copy(&r, self.job.comp, t, comp.background, format) {
                return Some(PendingPicture::SurfaceCopy(bytes));
            }
        }
        // Unsupported layout or a held lease at the credit limit. Keep
        // the GPU planar path before considering a full float readback.
        let PlaneSource::Rgb8(to) = source.planar() else {
            return accel.comp_frame_main10(&r, self.job.comp, t, comp.background).map(PendingPicture::Planar);
        };
        // Above 8 bpc the colour is dithered on its way to 8 bits, as in `Cx::pixels` (#2022). The
        // project's depth already includes Render Settings ▸ Color Depth.
        let to = Yuv420 { dither: self.project.settings.bit_depth != BitDepth::Bpc8, ..to };
        let Some(log) = self.kept.get().map(|k| k.log()) else {
            return accel.comp_frame_yuv420(&r, self.job.comp, t, comp.background, to).map(PendingPicture::Planar);
        };
        let planes = {
            let mut r = self.renderer_on(on);
            r.reads = Some(&log);
            accel.comp_frame_yuv420(&r, self.job.comp, t, comp.background, to)
        };
        self.note_reads(i, Some(log));
        planes.map(PendingPicture::Planar)
    }

    /// Charge recording and the exposed map wait to this picture. The encoder
    /// can block the producer for many frames between submission and dequeue.
    fn finish_yuv420(&self, i: u64, (w, h): (u32, u32), source: PlaneSource, recorded: std::time::Duration, planes: PendingPicture) -> Option<Pixels> {
        let wait = Instant::now();
        let planes = match planes {
            PendingPicture::Planar(pending) => {
                let p = pending.finish().filter(|p| p.fits(w, h) && source.accepts(p))?;
                Pixels::Yuv420(source.output(), p)
            }
            PendingPicture::SurfaceCopy(pending) => {
                let PlaneSource::Surface(format) = source else { return None };
                let bytes = pending.finish()?;
                if !valid_surface_bytes(&bytes, format, (w, h)) {
                    return None;
                }
                Pixels::Surface(format, bytes)
            }
            PendingPicture::Mapped(pending) => {
                let PlaneSource::Surface(format) = source else { return None };
                let lease = pending.finish()?;
                if !valid_surface(&lease, format, (w, h)) {
                    return None;
                }
                Pixels::Mapped(lease)
            }
        };
        // A frame rendered off `passes::comp_frame` ends here; on a `None` the fallback renders and ends it.
        if let Some(a) = self.job.accel {
            a.frame_end();
        }
        self.gpu_rendered.store(true, std::sync::atomic::Ordering::Relaxed);
        let elapsed = recorded + wait.elapsed();
        if let Some(ft) = &self.frame_times {
            ft.lock().unwrap_or_else(|e| e.into_inner()).push((i, elapsed.as_secs_f64()));
        }
        self.slow_planes.store(elapsed > AHEAD_MAX_FRAME, std::sync::atomic::Ordering::Relaxed);
        Some(planes)
    }

    /// Output frames `ks` as an encoder's 4:2:0 planes: the accelerator's ([`Cx::start_yuv420`])
    /// where it can, otherwise `fallback` of the frame rendered as usual. `fallback` (the
    /// conversion to 4:2:0) runs as part of rendering the frame, so no more than the frames being
    /// rendered are held as RGBA. A job that measures its compositor ([`Cx::probe`]) times the
    /// CPU's frames with their conversion when the accelerator's planes included theirs (#3725);
    /// when it gave none, both would pay for the same conversion, which would only hide which
    /// compositor is faster.
    fn yuv420_frames<T: Send>(
        &self,
        comp: &Comp,
        ks: Vec<u64>,
        size: (u32, u32),
        source: PlaneSource,
        (planes, fallback): (impl Fn(Pixels) -> T + Sync + Send, impl Fn(u64, Image) -> T + Sync + Send),
        pixels: fn(&T) -> Option<&Pixels>,
    ) -> Vec<T> {
        // As in `frames`: once the GPU has stopped for good, the rest render in parallel.
        let t = Instant::now();
        self.draw_nested(comp, &ks);
        let start = |k, on| (Instant::now(), self.start_yuv420(comp, k, size, source, on));
        let gave_planes = std::sync::atomic::AtomicBool::new(false);
        let finish = |k, on, (t0, started): (Instant, Option<PendingPicture>)| match started.and_then(|p| self.finish_yuv420(k, size, source, t0.elapsed(), p))
        {
            Some(p) => {
                gave_planes.store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(planes(p))
            }
            None => {
                let img = self.frame_on(comp, k, on);
                let measuring = self.choice().is_none();
                if measuring && !gave_planes.load(std::sync::atomic::Ordering::Relaxed) { Err(img) } else { Ok(fallback(k, img)) }
            }
        };
        let convert = |k, frame: Result<T, Image>| frame.unwrap_or_else(|img| fallback(k, img));
        let out = self.render_frames_by(
            ks,
            |k, on| finish(k, on, start(k, on)),
            convert,
            Some(Agreement {
                packed: &|frame| frame.as_ref().ok().and_then(pixels),
                matches: &|gpu, cpu| match (gpu, cpu) {
                    (Ok(g), Ok(c)) => pixels(g).zip(pixels(c)).is_some_and(|(g, c)| parity::matches(g, c)),
                    // Neither backend produced encoder planes. Both pictures
                    // still need the same CPU conversion outside the trial.
                    (Err(g), Err(c)) => g == c,
                    _ => false,
                },
            }),
            |mut ks, on, whole| {
                if on != crate::JobRenderer::Gpu || self.frame_times.is_some() || !self.takes_picture(comp, size, source) {
                    return whole(ks);
                }
                let mut out = Vec::with_capacity(ks.len());
                // Measure one full frame before admitting lookahead. A compositor probe may
                // already have done this. Do not restart the warm-up on each encoder batch.
                if !self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed) && !ks.is_empty() {
                    let rest = ks.split_off(1);
                    out.extend(whole(std::mem::replace(&mut ks, rest)));
                }
                let before = out.len();
                for (k, frame) in self.queued_planes(comp, &ks, size, source) {
                    out.push(match frame {
                        Some(p) => planes(p),
                        None => fallback(k, self.frame_on(comp, k, on)),
                    });
                }
                let done = out.len() - before;
                if done < ks.len() {
                    out.extend(whole(ks.split_off(done)));
                }
                out
            },
        );
        self.phases.add(Stage::Render, t);
        out
    }

    /// Fill before returning the oldest frame. The producer never needs an acknowledgement
    /// from the encoder to finish a map. Dropping the iterator cancels outstanding maps.
    fn queued_planes<'s>(
        &'s self,
        comp: &'s Comp,
        mut rest: &'s [u64],
        size: (u32, u32),
        source: PlaneSource,
    ) -> impl Iterator<Item = (u64, Option<Pixels>)> + 's {
        let (depth, workers) = self.plane_window(size, source.output());
        // Up to two mapped pictures can be held by the previous batch.
        // Leave room for a planar pair without waiting for that batch.
        let depth = if matches!(source, PlaneSource::Surface(_)) { depth.min(2) } else { depth };
        let mut pending = std::collections::VecDeque::with_capacity(depth);
        let submit = move |&k: &u64| {
            let start = Instant::now();
            let planes = self.start_yuv420(comp, k, size, source, crate::JobRenderer::Gpu);
            (k, start.elapsed(), planes)
        };
        std::iter::from_fn(move || {
            while !rest.is_empty() && self.job.accel.is_some_and(|a| a.available()) {
                let slow = self.slow_planes.load(std::sync::atomic::Ordering::Relaxed);
                let count = if slow { 1 } else { workers.min(rest.len()) };
                if (slow && !pending.is_empty()) || pending.len() + count > depth {
                    break;
                }
                let (next, tail) = rest.split_at(count);
                if let [k] = next {
                    pending.push_back(submit(k));
                } else {
                    use rayon::prelude::*;
                    pending.extend(next.par_iter().map(submit).collect::<Vec<_>>());
                }
                rest = tail;
            }
            let (k, recorded, started) = pending.pop_front()?;
            Some((k, started.and_then(|p| self.finish_yuv420(k, size, source, recorded, p))))
        })
    }

    /// Pending packed frames and simultaneous compositor recordings. Reserve space for
    /// cache growth and all pairs, even if the allocator sampled a peak between packs.
    /// Without a report or opt-in estimate use at most double buffering.
    fn plane_window(&self, (w, h): (u32, u32), to: Yuv420) -> (usize, usize) {
        let Some(accel) = self.job.accel else { return (1, 1) };
        // Recorder and map admission must use the same pressure reading.
        let snapshot = self.gpu_memory();
        let gpu = (self.backend() == crate::JobRenderer::Gpu).then(|| self.gpu_inflight(Some(snapshot)));
        let caps = Inflight { gpu, cpu: self.cpu_cap() };
        let memory = match snapshot {
            GpuMemory::Allocator(memory) => memory,
            GpuMemory::Shared(estimate) => {
                if !self.gpu_rendered.load(std::sync::atomic::Ordering::Relaxed) {
                    return (1, 1);
                }
                return estimated_plane_window(estimate, caps, |room| accel.yuv420_slots(w, h, to, room));
            }
        };
        let room = memory.map_or(u64::MAX, |m| if m.frame >= m.budget { 0 } else { m.budget.saturating_sub(m.peak).saturating_sub(m.reserve) });
        let max = if memory.is_some() { GPU_INFLIGHT_MAX } else { 2 };
        let depth = accel.yuv420_slots(w, h, to, room).min(max).min(caps.cpu.unwrap_or(max)).max(1);
        // Leave one slot submitted while parallel workers record the next group. Count
        // their additional working textures against the same room as the ring.
        let parallel = memory.is_some_and(|m| accel.yuv420_slots(w, h, to, room.saturating_sub(m.frame)) >= depth);
        let workers = if parallel && depth > 2 && caps.gpu.is_some_and(|n| n > 1) { 2 } else { 1 };
        (depth, workers)
    }

    /// Only stream after the first batch has settled the compositor. A blocking
    /// receiver needs an independent encode pool, including on a one-core host.
    pub(crate) fn stream_planes(&self, beside: &Beside, comp: &Comp, size: (u32, u32), input: Input) -> bool {
        self.plane_source(input).is_some_and(|source| self.takes_picture(comp, size, source))
            && self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Gpu)
            && self.job.accel.is_some_and(|a| a.available())
            && !self.slow_planes.load(std::sync::atomic::Ordering::Relaxed)
            && self.frame_times.is_none()
            && beside.0.as_ref().is_some_and(|pools| pools.encode.current_thread_index().is_none())
    }

    #[cfg(test)]
    fn send_planes(
        &self,
        comp: &Comp,
        ks: &[u64],
        held: &Held<Pixels>,
        size: (u32, u32),
        input: Input,
        mut send: impl FnMut(u64, Arc<Pixels>) -> bool,
    ) -> crate::Result<()> {
        self.send_plane_runs(comp, ks, held, size, input, |run, picture| run.iter().all(|&k| send(k, Arc::clone(picture))))
    }

    /// Steady-state RGB movie frames, with the same held poses as `shared`. Deliver
    /// each picture as soon as its map finishes, even when later maps are pending.
    pub(crate) fn send_plane_runs(
        &self,
        comp: &Comp,
        ks: &[u64],
        held: &Held<Pixels>,
        (w, h): (u32, u32),
        input: Input,
        mut send: impl FnMut(&[u64], &Arc<Pixels>) -> bool,
    ) -> crate::Result<()> {
        let source = self.plane_source(input).ok_or_else(|| crate::ExportError::Encode("unsupported packed input".into()))?;
        let on = crate::JobRenderer::Gpu;
        let t = Instant::now();
        self.caches.of(on).next_batch();
        let runs = self.runs(comp, ks);
        let layout = (self.number, Channels::Rgb, w, h, input);
        let mut last = held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().filter(|l| l.layout == layout);
        let mut continued = last
            .as_ref()
            .filter(|l| {
                l.key.is_some() && runs.first().is_some_and(|(key, _)| l.key == *key) && ks.first().is_some_and(|&first| l.frame.checked_add(1) == Some(first))
            })
            .map(|l| l.picture.clone());
        let draw: Vec<_> = runs.iter().skip(usize::from(continued.is_some())).filter_map(|(_, run)| run.first().copied()).collect();
        self.draw_nested(comp, &draw);
        let mut queue = self.queued_planes(comp, &draw, (w, h), source);
        self.add_time(Stage::Render, t);
        for (key, run) in runs {
            if self.job.options.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(crate::ExportError::Cancelled);
            }
            let Some((&first, &end)) = run.first().zip(run.last()) else { continue };
            // A previous picture matters only for a continuing run. Release
            // its mapping before refilling the producer queue. The encoder
            // and any continuing run still hold independent references.
            drop(last.take());
            let picture = if let Some(picture) = continued.take() {
                picture
            } else {
                self.timed(Stage::Render, || -> crate::Result<_> {
                    let frame = match queue.next() {
                        Some((k, _)) if k != first => return Err(crate::ExportError::Encode("out-of-order GPU map".into())),
                        Some((_, Some(p))) => p,
                        _ => input.pack(self, comp, &self.frame_on(comp, first, on), Channels::Rgb, w, h),
                    };
                    Ok(Arc::new(frame))
                })?
            };
            if !send(&run, &picture) {
                // The encoder's error is reported by the caller.
                return Ok(());
            }
            last = Some(Last { layout, picture, key, frame: end, files: None, proof: None });
        }
        *held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = last;
        Ok(())
    }

    /// Select the handoff before Auto probes. Both the probe and the rest
    /// of the group then use draw_gop's same per-renderer conversion.
    pub(crate) fn gpu_gop_planes(&self) -> bool {
        self.gpu_gop_planes_for(std::env::var_os("EFFECTCRAFT_GPU_GOP_PLANES").as_deref())
    }

    fn gpu_gop_planes_for(&self, setting: Option<&std::ffi::OsStr>) -> bool {
        setting.is_none_or(|s| s == "1")
            && self.job.options.kept.is_none()
            && !self.deferred()
            && self.choice().is_none_or(|c| c.renderer == crate::JobRenderer::Gpu)
            && self.job.accel.is_some_and(|a| a.available())
    }

    /// Keep this experiment to generated 2D artwork. In particular no file reads to repeat or
    /// attribute to another frame, temporal effects, shutter samples or expression evaluation.
    fn gop_hold_source(&self, comp: &Comp) -> bool {
        self.project.settings.bit_depth == BitDepth::Bpc8 && self.generated_gop_source(comp, false)
    }

    /// Only solid splice verifies every matte provider and each adaptive shutter placement.
    fn generated_gop_source(&self, comp: &Comp, solid_splice: bool) -> bool {
        use effectcraft_project::{AutoOrient, FrameBlend, GroupKind, ItemKind, LayerSource, Node};
        // (the caller checks that the CPU draws: an attached GPU does not matter)
        self.allows_builtin_replay(comp)
            && self.job.options.strict_footage
            && self.frame_times.is_none()
            && !self.job.output.crop.enabled
            && self.project.item(self.job.comp).is_some_and(|item| item.proxy.is_none())
            && comp.layers.iter().all(|layer| {
                let generated = match layer.source {
                    LayerSource::Solid { item } => self.project.item(item).is_some_and(|i| i.proxy.is_none() && matches!(i.kind, ItemKind::Solid(_))),
                    LayerSource::Text | LayerSource::Shape => true,
                    _ => false,
                };
                generated
                    && !layer.is_3d()
                    && !layer.switches.adjustment
                    && (solid_splice || layer.track_matte.is_none())
                    && layer.parent.is_none()
                    && layer.auto_orient == AutoOrient::Off
                    && (solid_splice || !layer.switches.motion_blur)
                    && layer.switches.frame_blend == FrameBlend::Off
                    && layer.masks().is_none_or(|m| m.children.is_empty())
                    && !layer.props.any_prop(&mut |p| p.has_expression())
                    && layer.props.children.iter().all(|node| match node {
                        Node::Group(g) => g.match_id == "transform" || !g.any_animated(),
                        Node::Prop(p) => !p.is_animated(),
                    })
                    && layer.effects().is_none_or(|fx| {
                        fx.groups().all(
                            |g| matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(), "ec.stylize.glow" | "ec.perspective.dropshadow")),
                        )
                    })
            })
    }

    /// Indices in this pass can be a key interval apart. Certify each of them individually.
    /// Never patch from a neighbour or keep a picture for a later pass.
    async fn held_gop_frames(&self, comp: &Comp, ks: &[u64], (w, h): (u32, u32), input: Input) -> Option<Vec<Pixels>> {
        if !self.can_hold() || self.choice()?.renderer != crate::JobRenderer::Cpu || !self.takes_planes(comp, (w, h)) {
            return None;
        }
        let Input::Yuv420(expected) = input else { return None };
        // Passes are bounded by the number of parallel GOPs. Reuse an earlier
        // pose even if another GOP between the two is showing a different one.
        let runs = self.timed(Stage::Render, || self.runs(comp, ks));
        let mut keys = Vec::new();
        let mut firsts = Vec::new();
        let mut order = Vec::with_capacity(ks.len());
        for (key, run) in runs {
            let first = *run.first()?;
            let slot = key.and_then(|k| keys.iter().position(|seen| *seen == Some(k))).unwrap_or_else(|| {
                keys.push(key);
                firsts.push(first);
                keys.len() - 1
            });
            order.extend(std::iter::repeat_n(slot, run.len()));
        }
        if firsts.len() == ks.len() || !self.can_hold() {
            return None;
        }
        let pictures = if self.use_cpu_sink(Channels::Rgb, input) {
            self.cpu_sink_frames(comp, firsts.clone(), (w, h), input)
        } else {
            self.frames(comp, firsts.clone(), |_, img| input.pack(self, comp, &img, Channels::Rgb, w, h)).await
        };
        if pictures.len() != firsts.len() || !self.can_hold() {
            return None;
        }
        let mut shared = Vec::with_capacity(pictures.len());
        for picture in pictures {
            let Pixels::Yuv420(mode, Frame420::Bits8(planes)) = picture else { return None };
            if mode != expected || !planes.fits(w, h) {
                return None;
            }
            shared.push(Arc::new(Frame420::Bits8(planes)));
        }
        if let Some(kept) = self.kept.get() {
            // Snapshot before recording any duplicates. A missing read log
            // cannot stand in for a known empty one, even on generated art.
            let files = firsts.iter().map(|&k| kept.files(k)).collect::<Option<Vec<_>>>()?;
            for (&k, &slot) in ks.iter().zip(&order) {
                if k != firsts[slot] {
                    kept.note(k, files[slot].clone());
                }
            }
        }
        Some(order.into_iter().map(|slot| Pixels::Held420(Arc::clone(&shared[slot]))).collect())
    }

    fn can_hold(&self) -> bool {
        self.sound() && !self.job.options.stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn exact_input(&self, comp: &Comp, (channels, w, h): (Channels, u32, u32), input: Input) -> Option<Yuv420> {
        let Input::Yuv420(to) = input else { return None };
        (self.can_hold()
            && self.job.options.strict_footage
            && self.frame_times.is_none()
            && !self.deferred()
            && self.choice()?.renderer == crate::JobRenderer::Cpu
            && std::ptr::eq(comp, self.comp()?)
            && (w, h) == crate::output_size(comp, self.settings, self.output)
            && channels == Channels::Rgb
            && !to.dither
            && matches!(to.codes, Codes420::Eight | Codes420::EightMean))
        .then_some(to)
    }

    /// The mux may have consumed the original log. Require the saved copy
    /// to show the resized reference has no external or untracked inputs.
    fn exact_reads(&self, files: Option<&ReadFiles>) -> bool {
        !self.output.resize.enabled || self.kept.get().is_none() || files.is_some_and(|f| f.is_complete() && f.is_empty() && !f.is_partial() && !f.is_unkeyed())
    }

    /// `draw` with the CPU `renderer`, noting what frame `k` was drawn from in a job that keeps
    /// what it encodes.
    fn drawn_noting<T>(&self, k: u64, renderer: &Renderer<'_>, draw: impl FnOnce(&Renderer<'_>) -> T) -> T {
        let Some(log) = self.kept.get().map(|k| k.log()) else { return draw(renderer) };
        let out = {
            let mut own = self.renderer_on(crate::JobRenderer::Cpu);
            own.reads = Some(&log);
            draw(&own)
        };
        self.note_reads(k, Some(log));
        out
    }

    /// What each slot of an exact batch was drawn from: the carried picture, then the frames drawn.
    fn slot_files(&self, carried: Option<Option<ReadFiles>>, drawn: &[u64]) -> Vec<Option<ReadFiles>> {
        carried.into_iter().chain(drawn.iter().map(|&k| self.kept.get()?.files(k))).collect()
    }

    fn exact_slot_files(&self, carried: Option<Option<ReadFiles>>, drawn: &[u64]) -> Option<Vec<Option<ReadFiles>>> {
        let files = self.slot_files(carried, drawn);
        if self.output.resize.enabled && !files.iter().all(|f| self.exact_reads(f.as_ref())) {
            return None;
        }
        Some(files)
    }

    /// A frame that shows a slot's picture was drawn from the slot's files. Where those are not
    /// known the frame has no record, and what is encoded from it is not kept for a later export.
    fn note_slots(&self, ks: &[u64], slots: &[usize], files: &[Option<ReadFiles>]) {
        let Some(kept) = self.kept.get() else { return };
        for (&k, &slot) in ks.iter().zip(slots) {
            match files.get(slot).cloned().flatten() {
                Some(files) => kept.note(k, files),
                None => kept.forget(k),
            }
        }
    }

    /// Cold references may use row conversion even when later frames
    /// will patch the resulting planes. Return ordinary RGBA on refusal
    /// so the caller retains its usual conversion scheduling.
    fn reference_420(&self, renderer: &Renderer<'_>, comp: &Comp, t: Tick, to: Yuv420) -> Result<Frame420, Vec<u8>> {
        self.packed_with(
            renderer,
            t,
            Pack::Over(comp.background),
            |rows| match self.pack_rows::<Pixels>(Input::Yuv420(to), rows, (comp.width, comp.height))? {
                Pixels::Yuv420(_, planes) => Some(planes),
                _ => None,
            },
            |img, bg| {
                if to.dither || (img.width, img.height) != (comp.width, comp.height) {
                    return None;
                }
                to.over_movie_fitted(img, bg, comp.width, comp.height)
            },
        )
    }

    /// Native references keep the same packed CPU path as shared().
    fn native_references(&self, comp: &Comp, ks: Vec<u64>, to: Yuv420) -> Option<Vec<Pixels>> {
        let (w, h) = (comp.width, comp.height);
        let renderer = self.part_renderer(comp, w, h)?;
        let draw = |k, _| {
            let FrameSample::Progressive(t) = self.job.settings.sample(comp, k) else { return None };
            let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
            Some(self.drawn_noting(k, &renderer, |r| self.reference_420(r, comp, t, to)))
        };
        self.render_frames(ks, draw, |_, picture| {
            let planes = picture?.unwrap_or_else(|rgba| to.convert(&rgba, w as usize, h as usize));
            Some(Pixels::Yuv420(to, planes))
        })
        .into_iter()
        .collect()
    }

    /// Only the previous completed movie tail can occupy slot zero without a draw.
    async fn exact_movie(&self, comp: &Comp, ks: &[u64], held: &Held<Pixels>, to: Yuv420) -> Option<Vec<Arc<Pixels>>> {
        let (&first, &frame) = ks.first().zip(ks.last())?;
        let (w, h) = crate::output_size(comp, self.settings, self.output);
        let carry = {
            let last = held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            last.as_ref()
                .filter(|b| b.proof == Some(Proof::Whole(self.number)) && b.frame.checked_add(1) == Some(first))
                .filter(|b| self.exact_reads(b.files.as_ref()))
                .filter(|b| matches!(b.picture.as_ref(), Pixels::Yuv420(mode, Frame420::Bits8(p)) if *mode == to && p.fits(w, h)))
                .map(|b| (b.frame, Arc::clone(&b.picture), b.files.clone()))
        };
        let batch = self.timed(Stage::Render, || crate::cert::ExactBatch::for_pass(self, carry.as_ref().map(|c| c.0), ks))?;
        // Keep partial redraws for moving batches. A cold singleton can seed
        // the next window even under a one-frame admission cap.
        if (batch.draw.len() == ks.len() && (ks.len() > 1 || carry.is_some())) || !self.can_hold() {
            return None;
        }
        self.caches.of(crate::JobRenderer::Cpu).next_batch();
        let drawn = batch.draw.clone();
        let mut pictures = Vec::with_capacity(batch.draw.len() + usize::from(carry.is_some()));
        let mut carried = None;
        if let Some((_, picture, files)) = carry {
            pictures.push(picture);
            carried = Some(files);
        }
        let made = if batch.draw.is_empty() {
            Vec::new()
        } else if self.output.resize.enabled {
            // Render, resize and pad each distinct canvas exactly as the full
            // CPU job would. Retain only the resulting coded planes.
            self.draw_gop(comp, batch.draw, (Channels::Rgb, w, h), Input::Yuv420(to), false).await
        } else {
            self.timed(Stage::Render, || self.native_references(comp, batch.draw, to))?
        };
        for picture in made {
            if !matches!(&picture, Pixels::Yuv420(mode, Frame420::Bits8(p)) if *mode == to && p.fits(w, h)) {
                return None;
            }
            pictures.push(Arc::new(picture));
        }
        if !self.can_hold() {
            return None;
        }
        let out = batch.slots.iter().map(|&i| pictures.get(i).cloned()).collect::<Option<Vec<_>>>()?;
        let files = self.exact_slot_files(carried, &drawn)?;
        self.note_slots(ks, &batch.slots, &files);
        let files = batch.slots.last().and_then(|&slot| files.get(slot).cloned().flatten());
        let layout = (self.number, Channels::Rgb, w, h, Input::Yuv420(to));
        let last = Last { layout, frame, proof: Some(Proof::Whole(self.number)), key: None, picture: Arc::clone(out.last()?), files };
        *held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(last);
        Some(out)
    }

    /// A pass can request A, B, A at unrelated display indices. Restore the
    /// requested order with shared immutable planes, preserving all submissions.
    async fn exact_gop(&self, comp: &Comp, ks: &[u64], to: Yuv420) -> Option<Vec<Pixels>> {
        use crate::cert::ExactBatch;

        if !self.output.resize.enabled
            && to.codes == Codes420::Eight
            && let Some(movers) = self
                .card_movers
                .get_or_init(|| if crate::switch::Exact::CardHolds.on() { self.timed(Stage::Render, || crate::cert::card_movers(self.job)) } else { None })
        {
            return self.timed(Stage::Render, || self.card_frames(comp, ks, to, movers));
        }
        let (w, h) = crate::output_size(comp, self.settings, self.output);
        let slot = || self.retained_gop_picture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let carry = slot().take().filter(|c| c.to == to && c.picture.fits(w, h) && self.exact_reads(c.files.as_ref()));
        let previous = carry.as_ref().map(|c| c.index);
        let batch = self.timed(Stage::Render, || ExactBatch::for_pass(self, previous, ks))?;
        // A repeated pose in this pass is a useful seed. For a pass with just
        // one sample of a plateau, compare each request with its successor.
        // This is only a retention hint. No future frame is drawn or credited.
        let hit = previous.is_some() && batch.slots.contains(&0);
        let seed = if hit {
            None
        } else {
            self.timed(Stage::Render, || {
                if let Some(i) = batch.slots.iter().enumerate().position(|(i, s)| batch.slots[..i].contains(s)) {
                    return Some(i);
                }
                let mut pairs = [0; 64];
                let n = ks.len().min(pairs.len() / 2);
                let last = self.settings.frame_count(comp).checked_sub(1)?;
                for (pair, &k) in pairs.as_chunks_mut::<2>().0.iter_mut().zip(ks) {
                    pair.copy_from_slice(&[k, k.saturating_add(1).min(last)]);
                }
                let hints = ExactBatch::for_pass(self, None, &pairs[..2 * n])?;
                hints.slots.as_chunks::<2>().0.iter().enumerate().position(|(i, pair)| ks[i] < last && pair[0] == pair[1])
            })
        };
        if (!hit && seed.is_none()) || !self.can_hold() {
            return None;
        }
        let drawn = batch.draw.clone();
        let pictures = if batch.draw.is_empty() { Vec::new() } else { self.draw_gop(comp, batch.draw, (Channels::Rgb, w, h), Input::Yuv420(to), false).await };
        if !self.can_hold() {
            return None;
        }
        let mut planes = Vec::with_capacity(pictures.len() + usize::from(previous.is_some()));
        if let Some(c) = &carry {
            planes.push(Arc::clone(&c.picture));
        }
        for picture in pictures {
            let Pixels::Yuv420(mode, frame @ Frame420::Bits8(_)) = picture else { return None };
            if mode != to || !frame.fits(w, h) {
                return None;
            }
            planes.push(Arc::new(frame));
        }
        let out = batch.slots.iter().map(|&i| planes.get(i).cloned().map(Pixels::Held420)).collect::<Option<Vec<_>>>()?;
        let files = self.exact_slot_files(carry.as_ref().map(|c| c.files.clone()), &drawn)?;
        self.note_slots(ks, &batch.slots, &files);
        if hit {
            let reused = batch.slots.iter().filter(|&&s| s == 0).count();
            log::debug!(target: "effectcraft_export", "Certified GOP carry from {previous:?} supplied {reused} of {} pictures", ks.len());
            *slot() = carry;
        } else if let Some(i) = seed {
            drop(planes);
            drop(carry);
            let Pixels::Held420(picture) = out.get(i)? else { return None };
            let files = batch.slots.get(i).and_then(|&slot| files.get(slot).cloned().flatten());
            let retained = GopHold::retain(*ks.get(i)?, to, picture, files, self.options.cache_budget);
            *slot() = retained;
        }
        Some(out)
    }

    /// Default only the exact byte-to-plane case. Keep geometry, deep
    /// conversion and external surfaces on their existing opt-in paths.
    pub(crate) fn admit_hevc_rows(&self, comp: &Comp, size: (u32, u32)) {
        if self.output.format == OutputFormat::Hevc
            && !cfg!(target_arch = "wasm32")
            && self.output.channels == Channels::Rgb
            && self.project.settings.bit_depth == BitDepth::Bpc8
            && self.settings.field_render == FieldRender::Off
            && !self.output.crop.enabled
            && !self.output.resize.enabled
            && self.options.strict_footage
            && self.frame_times.is_none()
            && size.0.is_multiple_of(2)
            && size.1.is_multiple_of(2)
            && size == self.settings.output_size(comp)
        {
            let _ = self.hevc_rows.set(true);
        }
    }

    fn cpu_rows(&self) -> bool {
        self.cpu_sink || self.hevc_rows.get() == Some(&true)
    }

    fn pack_rows<T: Picture>(&self, input: T::Packing, rows: &effectcraft_render::ByteRows<'_>, size: (u32, u32)) -> Option<T> {
        let picture = T::from_rows(input, rows, size)?;
        self.packed_row_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(picture)
    }

    /// Admit only a settled CPU job. Leave Auto measurements, deferred passes,
    /// per-frame render timings and non-RGB channel policies on the original path.
    fn use_cpu_sink(&self, channels: Channels, input: Input) -> bool {
        (self.cpu_rows() || (self.main10_geometry && matches!(input, Input::Main10 { .. })))
            && channels == Channels::Rgb
            && self.frame_times.is_none()
            && !self.deferred()
            && self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu)
            && match input {
                Input::Main10 { .. } => self.project.settings.bit_depth != BitDepth::Bpc8,
                Input::ByteSurface(_) => self.project.settings.bit_depth == BitDepth::Bpc8,
                Input::Yuv420(to) => to.codes == Codes420::Eight || self.project.settings.bit_depth == BitDepth::Bpc8,
                _ => false,
            }
    }

    fn main10_picture(&self, planes: effectcraft_raster::yuv::Planes<u16>, share_with_gop: bool) -> Pixels {
        self.main10_packs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if share_with_gop { Pixels::Hevc10(Arc::new(planes)) } else { Pixels::Yuv420(Codes420::Ten.into(), Frame420::Bits10(planes)) }
    }

    /// GOP requests can bypass shared(), including sparse and reordered
    /// passes. Preserve the same read log and accelerator frame lifetime
    /// as render_sample. A decline returns the already rendered float image.
    fn cpu_sink_sample(&self, comp: &Comp, k: u64, on: crate::JobRenderer, size: (u32, u32), input: Input) -> Result<Pixels, Sample> {
        let (w, h) = size;
        if on == crate::JobRenderer::Cpu
            && self.clip_crop
            && (!self.job.output.resize.enabled || self.job.output.resize.quality == ResizeQuality::High)
            && let Input::Main10 { share_with_gop } = input
        {
            let (img, window) = effectcraft_render::passes::block_on(self.render_window(comp, k, on));
            let Some(window) = window else { return Err(Sample::Full(img)) };
            let visible = self.visible_size(comp);
            let Some(p) = window.main10(&img, comp.background, self.job.output.resize, visible, size) else {
                return Err(Sample::Cropped { visible, img: window.finish(img) });
            };
            return Ok(self.main10_picture(p, share_with_gop));
        }
        if on == crate::JobRenderer::Cpu
            && matches!(input, Input::ByteSurface(_) | Input::Yuv420(Yuv420 { dither: false, .. }))
            && w.is_multiple_of(2)
            && h.is_multiple_of(2)
            && let FrameSample::Progressive(t) = self.job.settings.sample(comp, k)
            && let Some((renderer, None)) = self.byte_renderer(comp, w, h, false)
        {
            let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
            return self
                .drawn_noting(k, &renderer, |r| {
                    if let Some(hit) = self.preview(r, t) {
                        let pixels = hit.packed_with(Pack::Over(comp.background), |rows| self.pack_rows::<Pixels>(input, rows, size));
                        return Ok(pixels.unwrap_or_else(|rgba| Pixels::from_bytes(input, rgba, size)));
                    }
                    r.comp_frame_cpu_over_with(self.job.comp, t, comp.background, |rows| self.pack_rows::<Pixels>(input, rows, size))
                })
                .map_err(Sample::Full);
        }
        Err(effectcraft_render::passes::block_on(self.render_sample(comp, k, on)))
    }

    /// Finish before returning the render slot, including on a geometry miss.
    /// Only packed pictures can accumulate in a capped render window.
    fn cpu_sink_frames(&self, comp: &Comp, ks: Vec<u64>, (w, h): (u32, u32), input: Input) -> Vec<Pixels> {
        let program = crate::egraph::Program::compile(
            input,
            self.project.settings.bit_depth,
            self.job.output,
            self.output_scale(),
            self.job.settings.output_size(comp),
            (w, h),
        );
        let draw = |k, on| {
            let sample = match self.cpu_sink_sample(comp, k, on, (w, h), input) {
                Ok(pixels) => return pixels,
                Err(sample) => sample,
            };
            if let Sample::Full(img) = &sample
                && let Some(pixels) = program.as_ref().and_then(|p| p.run(img, comp.background))
            {
                return pixels;
            }
            if let Input::Main10 { share_with_gop } = input {
                let om = self.job.output;
                let planes = match &sample {
                    Sample::Full(img) => crate::deep::sink::main10(img, comp.background, om, self.output_scale(), (w, h)),
                    Sample::Cropped { img, visible } => crate::deep::sink::main10_region(img, comp.background, om.resize, (0, 0, 0, 0), *visible, (w, h)),
                };
                if let Some(p) = planes {
                    return self.main10_picture(p, share_with_gop);
                }
            }
            let img = sample.finish(self);
            input.pack(self, comp, &img, Channels::Rgb, w, h)
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            self.render_frames(ks, draw, |_, pixels| pixels)
        })
    }

    /// GPU rounding may differ by a colour code. Do not introduce that
    /// conversion into a persistent job whose cache key cannot distinguish it.
    fn movie_pack(&self, comp: &Comp, (channels, w, h): (Channels, u32, u32), input: Input) -> Option<MoviePack> {
        if !matches!(input, Input::Rgba8)
            || self.job.options.kept.is_some()
            || self.job.accel.is_none()
            || self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu)
            || !self.takes_planes(comp, (w, h))
        {
            return None;
        }
        let om = self.job.output;
        match om.format {
            OutputFormat::WebM if channels == Channels::Rgba && om.webm_codec == effectcraft_project::render_queue::WebmVideoCodec::Vp9 => {
                Some(MoviePack::Vp9Alpha(om.alpha_mode))
            }
            OutputFormat::Uncompressed | OutputFormat::ProRes => Some(match channels {
                Channels::Rgb => MoviePack::Over(comp.background),
                Channels::Rgba => MoviePack::Rgba(om.alpha_mode),
                Channels::Alpha => MoviePack::Matte,
            }),
            _ => None,
        }
    }

    /// Complete a byte readback inside the render slot. Validate both streams
    /// before either VP9 encoder advances. A decline redraws the same sample.
    fn movie_bytes(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), to: MoviePack) -> Vec<Pixels> {
        let t = Instant::now();
        self.draw_nested(comp, &ks);
        let packed = |k, on| {
            let FrameSample::Progressive(time) = self.job.settings.sample(comp, k) else { return None };
            let r = self.renderer_on(on);
            let accel = r.active_accel()?;
            let count = (w as usize).checked_mul(h as usize)?;
            let start = Instant::now();
            let bytes = accel.comp_frame_movie8(&r, self.job.comp, time, to, self.project.settings.bit_depth != BitDepth::Bpc8)?;
            let frame = match (to, bytes) {
                (MoviePack::Vp9Alpha(_), MovieBytes::Vp9Alpha(p, a)) if a.len() == count && p.fits(w, h) => Pixels::Vp9Alpha(p, a),
                (MoviePack::Over(_) | MoviePack::Rgba(_) | MoviePack::Matte, MovieBytes::Rgba(px)) if px.len() == count.checked_mul(4)? => Pixels::Rgba(px),
                _ => return None,
            };
            accel.frame_end();
            self.gpu_rendered.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(ft) = &self.frame_times {
                ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((k, start.elapsed().as_secs_f64()));
            }
            Some(frame)
        };
        let draw = |k, on| packed(k, on).unwrap_or_else(|| Pixels::Rgba(self.pixels(&self.frame_on(comp, k, on), comp, channels, w, h)));
        let pictures = self.render_frames(ks, draw, |_, p| p);
        self.phases.add(Stage::Render, t);
        pictures
    }

    /// The parallel GOP scheduler supplies independent indices and already owns the lookahead.
    /// Finish each request in its render slot, without a second queue.
    /// GPU rounding may differ, so leave jobs configured to keep encoded pictures on their
    /// original path. The cache key does not distinguish the two conversions.
    pub(crate) async fn gop_frames(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), input: Input, packed: bool) -> Vec<Pixels> {
        if packed && self.keyed_holds && channels == Channels::Rgb && matches!(input, Input::Yuv420(Yuv420 { dither: false, .. }) | Input::Main10 { .. }) {
            self.settle_constant_movie(comp, &ks, HOLD_PROBE_BUDGET);
        }
        // After a CPU win the following groups can use CPU-only holds and tiles.
        let packed = packed && self.choice().is_none_or(|c| c.renderer == crate::JobRenderer::Gpu);
        if self.exact_holds
            && !packed
            && let Some(to) = self.exact_input(comp, (channels, w, h), input)
            && let Some(pictures) = self.exact_gop(comp, &ks, to).await
        {
            return pictures;
        }
        if self.sparse_tiles
            && !packed
            && let Some(pictures) = self.timed(Stage::Render, || self.tile_gop(comp, &ks, (channels, w, h), input))
        {
            return pictures;
        }
        if !self.exact_holds
            && !packed
            && ks.len() > 1
            && channels == Channels::Rgb
            && matches!(input, Input::Yuv420(Yuv420 { codes: Codes420::Eight | Codes420::EightMean, dither: false }))
            && *self
                .gop_holds
                .get_or_init(|| std::env::var("EFFECTCRAFT_GOP_HOLDS").is_ok_and(|v| v == "1") && self.timed(Stage::Render, || self.gop_hold_source(comp)))
            && let Some(pictures) = self.held_gop_frames(comp, &ks, (w, h), input).await
        {
            return pictures;
        }
        if self.keyed_holds
            && let Some(pictures) = self.keyed_gop(comp, &ks, (channels, w, h), input, packed).await
        {
            return pictures;
        }
        self.draw_gop(comp, ks, (channels, w, h), input, packed).await
    }

    /// Frames of one pass that show one picture ([`Cx::held_key`], as [`Cx::shared`] goes by for
    /// consecutive frames) drawn once, on either compositor and whatever the comp is made of.
    /// Only a certified interval of generated artwork may cross a pass boundary.
    async fn keyed_gop(&self, comp: &Comp, ks: &[u64], size: (Channels, u32, u32), input: Input, packed: bool) -> Option<Vec<Pixels>> {
        use held_interval::Key;
        use rayon::prelude::*;

        // (the encoders take these two as shared planes)
        if ks.is_empty()
            || !self.job.options.strict_footage
            || self.frame_times.is_some()
            || size.0 != Channels::Rgb
            || !matches!(input, Input::Yuv420(Yuv420 { dither: false, .. }) | Input::Main10 { .. })
            || !self.can_hold()
        {
            return None;
        }
        let interval = self.timed(Stage::Render, || self.gop_interval(comp, ks, size, input, packed));
        if ks.len() < 2 && interval.is_none() {
            return None;
        }
        let keys: Vec<_> = self.timed(Stage::Render, || {
            ks.par_iter()
                .map(|&k| {
                    if interval.as_ref().is_some_and(|span| span.contains(self, comp, k)) {
                        Some(Key::Interval)
                    } else {
                        self.held_key(comp, k).map(Key::Picture)
                    }
                })
                .collect()
        });
        let mut seen = std::collections::HashMap::new();
        let carry = interval.as_ref().and_then(|span| span.reference(self, comp));
        let base = usize::from(carry.is_some());
        if carry.is_some() {
            seen.insert(Key::Interval, 0);
        }
        let mut firsts = Vec::with_capacity(ks.len());
        let mut slots = Vec::with_capacity(ks.len());
        for (&k, key) in ks.iter().zip(keys) {
            let next = firsts.len() + base;
            let slot = match key {
                Some(key) => *seen.entry(key).or_insert(next),
                None => next,
            };
            if slot == next {
                firsts.push(k);
            }
            slots.push(slot);
        }
        if firsts.len() == ks.len() && interval.is_none() {
            return None;
        }
        let drawn = if firsts.is_empty() { Vec::new() } else { self.draw_gop(comp, firsts.clone(), size, input, packed).await };
        // A fallback can invalidate the compositor key during the draw.
        if !self.can_hold() || drawn.len() != firsts.len() {
            return None;
        }
        let mut pictures = Vec::with_capacity(drawn.len() + base);
        let carried = carry.map(|(picture, files)| {
            pictures.push(Pixels::Held420(picture));
            files
        });
        for picture in drawn {
            if interval.is_some() && !matches!(&picture, Pixels::Yuv420(mode, Frame420::Bits8(p)) if input == Input::Yuv420(*mode) && p.fits(size.1, size.2)) {
                return None;
            }
            pictures.push(match picture {
                Pixels::Yuv420(_, planes) => Pixels::Held420(Arc::new(planes)),
                shared @ (Pixels::Held420(_) | Pixels::Hevc10(_)) => shared,
                _ => return None,
            });
        }
        let complete = slots.iter().map(|&slot| pictures.get(slot)?.share()).collect::<Option<Vec<_>>>()?;
        let files = self.slot_files(carried, &firsts);
        if base == 0
            && let Some(span) = interval
            && let Some(&slot) = seen.get(&Key::Interval)
        {
            span.retain(self, *firsts.get(slot)?, pictures.get(slot)?, files.get(slot)?.clone());
        }
        self.note_slots(ks, &slots, &files);
        log::debug!(target: "effectcraft_export", "GOP pass drew {} of {} pictures", firsts.len(), ks.len());
        Some(complete)
    }

    /// Draw every one of `ks`.
    async fn draw_gop(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), input: Input, packed: bool) -> Vec<Pixels> {
        if self.use_cpu_sink(channels, input) {
            return self.cpu_sink_frames(comp, ks, (w, h), input);
        }
        if packed && let Some(to) = self.movie_pack(comp, (channels, w, h), input) {
            return self.movie_bytes(comp, ks, (channels, w, h), to);
        }
        let render = |_: u64, img: Image| input.pack(self, comp, &img, channels, w, h);
        if packed
            && self.job.options.kept.is_none()
            && let Some(source) = self.plane_source(input)
            && channels == Channels::Rgb
            && self.takes_picture(comp, (w, h), source)
            && self.job.accel.is_some_and(|a| a.available())
        {
            let t = Instant::now();
            self.draw_nested(comp, &ks);
            let draw = |k, on| {
                let start = Instant::now();
                self.start_yuv420(comp, k, (w, h), source, on)
                    .and_then(|p| self.finish_yuv420(k, (w, h), source, start.elapsed(), p))
                    .unwrap_or_else(|| render(k, self.frame_on(comp, k, on)))
            };
            // Independent GOP workers own the queue, but Auto must apply
            // the same sample test as a sequential movie before publishing.
            let frames = self.render_frames_by(
                ks,
                draw,
                |_, pixels| pixels,
                Some(Agreement { matches: &parity::matches, packed: &|p| Some(p) }),
                |ks, _, whole| whole(ks),
            );
            self.phases.add(Stage::Render, t);
            frames
        } else {
            self.frames(comp, ks, render).await
        }
    }

    /// Output frames `ks` as a movie encoder takes them (`input`). `held` has the
    /// frames before `ks` ([`Cx::shared`]).
    pub(crate) async fn movie_frames(
        &self,
        comp: &Comp,
        ks: Vec<u64>,
        held: &Held<Pixels>,
        (channels, w, h): (Channels, u32, u32),
        input: Input,
    ) -> Vec<Arc<Pixels>> {
        if channels == Channels::Rgb && self.plane_source(input).is_some() {
            self.settle_constant_movie(comp, &ks, HOLD_PROBE_BUDGET);
        }
        if self.sparse_tiles {
            // Consume a tile reference even on refusal. Generic key-based
            // patching cannot verify the previous uniform-cell partition.
            let tail = held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take_if(|b| matches!(b.proof, Some(Proof::Tiles(..))));
            if let Some((mode, out)) = self.timed(Stage::Render, || self.tile_movie(comp, &ks, tail, (channels, w, h), input)) {
                if let Some((&frame, picture)) = ks.last().zip(out.last()) {
                    let layout = (self.number, channels, w, h, input);
                    let last = Last { layout, frame, proof: Some(Proof::Tiles(self.number, mode)), key: None, picture: Arc::clone(picture), files: None };
                    *held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(last);
                }
                return out;
            }
        }
        // A surface request may still be waiting for GPU admission when Auto
        // chooses the CPU. Its owned NV12 retry must accept subsequent damage,
        // just like a picture that started on the packed byte compositor.
        let cpu_input = match (input, input.planar(), self.project.settings.bit_depth) {
            (Input::Surface { .. }, Input::Yuv420(to), BitDepth::Bpc8) if to.codes == Codes420::Eight => Input::ByteSurface(crate::encode::ByteSurface::Nv12),
            _ => input,
        };
        let exact = if self.exact_holds { self.exact_input(comp, (channels, w, h), input) } else { None };
        // The generic partial-draw fallback also consumes this tail. Never
        // let it patch or carry a certified reference from another conversion.
        if self.exact_holds || held.certify {
            let mut last = held.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(b) = last.as_ref()
                && let Some(Proof::Whole(job)) = b.proof
            {
                let compatible = match (cpu_input, b.picture.as_ref()) {
                    (Input::Yuv420(to), Pixels::Yuv420(mode, planes)) => to == *mode && planes.fits(w, h),
                    (Input::ByteSurface(to), Pixels::ByteSurface(mode, bytes)) => to == *mode && to.byte_len(w, h) == Some(bytes.len()),
                    (Input::Rgba8, Pixels::Rgba(_)) => true,
                    _ => false,
                };
                if job != self.number
                    || channels != Channels::Rgb
                    || (w, h) != crate::output_size(comp, self.settings, self.output)
                    || !compatible
                    || (self.output.resize.enabled && (exact.is_none() || !self.exact_reads(b.files.as_ref())))
                {
                    *last = None;
                }
            }
        }
        if let Some(to) = exact
            && let Some(out) = self.exact_movie(comp, &ks, held, to).await
        {
            return out;
        }
        let render = |_: u64, img: Image| cpu_input.pack(self, comp, &img, channels, w, h);
        self.shared(comp, ks, held, (channels, w, h), cpu_input, async |ks| match (self.plane_source(input), input) {
            _ if self.use_cpu_sink(channels, cpu_input) => self.cpu_sink_frames(comp, ks, (w, h), cpu_input),
            // Frames the accelerator can convert itself come back as planes (12 MB, 25 at 10 bits,
            // instead of 133 MB of RGBA f32 read back at 4K); everything else renders and converts.
            // Deferred readbacks (a browser worker) keep their pass-based path: no blocking there.
            (Some(source), _) if channels == Channels::Rgb && !self.deferred() => {
                self.yuv420_frames(comp, ks, (w, h), source, (std::convert::identity, render), |p| Some(p))
            }
            (_, Input::ProRes(chroma)) if self.can_pack_master(comp, (w, h)) => self.master_frames(comp, ks, (channels, w, h), chroma),
            (_, Input::ProRes(chroma)) if self.use_master_crop() => self.cropped_masters(comp, ks, (channels, w, h), chroma),
            _ => match self.movie_pack(comp, (channels, w, h), input) {
                Some(to) => self.movie_bytes(comp, ks, (channels, w, h), to),
                None => self.frames(comp, ks, render).await,
            },
        })
        .await
    }

    fn output_scale(&self) -> f64 {
        self.comp().map(|c| self.job.settings.effective_scale(c)).unwrap_or_else(|| self.job.settings.resolution.clamp(0.01, 4.0))
    }

    /// A scaled ladder branches from the float canvas. Do not silently replace
    /// direct GPU plane conversion or a device resize with the CPU packer.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn ladder_resize_compatible(&self, other: &OutputModule) -> bool {
        let Some(comp) = self.comp() else { return false };
        if self.choice().is_none() {
            // Match the first single-frame ladder draw. The normal probe sets
            // the queue's shared choice, including its short-job GPU rule.
            self.timed(Stage::Render, || {
                let draw = |k, on| effectcraft_render::passes::block_on(self.render_region(comp, k, on));
                drop(self.probe(&[0], &draw, None));
            });
        }
        if self.backend() == crate::JobRenderer::Cpu || self.job.accel.is_none() {
            return true;
        }
        if self.output.channels != Channels::Rgb || self.settings.field_render != FieldRender::Off {
            return true;
        }
        // Both recipes have the same crop, depth and profile. Match the
        // exclusions in takes_planes, plane_source and packed_resize.
        let scale = self.output_scale();
        let (w, h) = effectcraft_render::frame_size(comp.width, comp.height, scale);
        let logged = self.kept.get().is_some();
        let deep = self.project.settings.bit_depth != BitDepth::Bpc8 && self.output.codec.profile == effectcraft_project::render_queue::CodecProfile::Main10;
        // Test both rungs. Only the second one may be an exact half.
        let device_resize = |output: &OutputModule| self.gpu_planar_resize.allows((w, h), output.frame_size(w, h, scale));
        self.output.crop.edges(w, h, scale) != (0, 0, 0, 0)
            || (deep && logged)
            || (self.output.resize.enabled && other.resize.enabled && (logged || (!device_resize(self.output) && !device_resize(other))))
    }

    /// Software ladders need the woven, cropped image before any output
    /// resize. Their admission excludes deferred readback and per-frame logging.
    pub(crate) fn ladder_source(&self, comp: &Comp, i: u64) -> Option<Image> {
        self.timed(Stage::Render, || {
            let render = |k, on| effectcraft_render::passes::block_on(self.render_region(comp, k, on));
            self.render_frames(vec![i], render, |_, (img, clipped)| if clipped { img } else { self.crop_output(img, self.output_scale()) }).pop()
        })
    }

    fn crop_output(&self, img: Image, scale: f64) -> Image {
        let (t, l, b, r) = self.job.output.crop.edges(img.width, img.height, scale);
        if (t, l, b, r) == (0, 0, 0, 0) { img } else { crop(img, t, l, b, r) }
    }

    /// Output Module ▸ Crop, then Resize.
    fn crop_resize(&self, img: Image) -> Image {
        let scale = self.output_scale();
        // frame_size applies crop itself: use the original frame and the same scale as edges.
        let (w, h) = self.job.output.frame_size(img.width, img.height, scale);
        let om = self.job.output;
        if om.crop.enabled
            && om.resize.enabled
            && om.resize.quality == ResizeQuality::High
            && let Some(plan) = cropped_bicubic(&img, om.crop.edges(img.width, img.height, scale), (w, h))
        {
            return plan.render();
        }
        self.resize_cropped(self.crop_output(img, scale), w, h)
    }

    pub(crate) fn resize_cropped(&self, img: Image, w: u32, h: u32) -> Image {
        let resize = self.job.output.resize;
        if !resize.enabled || (w, h) == (img.width, img.height) {
            return img;
        }
        resize_output(&img, w, h, resize.quality)
    }

    /// 8-bit RGBA of the requested channels cropped/padded to `w`×`h` (codec rounding): RGB over
    /// the comp background (opaque), RGB + Alpha straight or premultiplied, or the alpha matte.
    /// When the render runs above 8 bpc, the colour is dithered on its way to 8 bits, as After
    /// Effects dithers colours converted down to 8 bpc for rendering and export, so gradients
    /// rendered at 16 or 32 bpc don't band (#2022). An 8 bpc render has no finer values to
    /// dither, so its output stays byte for byte what it was.
    pub fn pixels(&self, img: &Image, comp: &Comp, channels: Channels, w: u32, h: u32) -> Vec<u8> {
        let _span = crate::sequence_census::span(self.png_census, "convert");
        let dither = self.project.settings.bit_depth != BitDepth::Bpc8;
        self.pixels_with(img, comp, channels, w, h, dither)
    }

    /// How [`Cx::pixels`] makes the bytes of a frame it does not dither.
    fn pack(&self, comp: &Comp, channels: Channels) -> Pack {
        match (channels, self.job.output.alpha_mode) {
            (Channels::Rgb, _) => Pack::Over(comp.background),
            (Channels::Rgba, AlphaMode::Straight) => Pack::Straight,
            (Channels::Rgba, AlphaMode::Premultiplied) => Pack::Premultiplied,
            (Channels::Alpha, _) => Pack::Alpha,
        }
    }

    /// [`Cx::pixels`], dithering the colour or not (a GIF palette gains nothing from dither noise).
    pub fn pixels_with(&self, img: &Image, comp: &Comp, channels: Channels, w: u32, h: u32, dither: bool) -> Vec<u8> {
        let px = match channels {
            Channels::Rgb if dither => img.to_rgba8_over_dithered(comp.background),
            Channels::Rgba if dither => match self.job.output.alpha_mode {
                AlphaMode::Straight => img.to_rgba8_dithered(),
                AlphaMode::Premultiplied => img.to_rgba8_premultiplied_dithered(),
            },
            _ => img.packed(self.pack(comp, channels)),
        };
        crate::fit(px, img.width, img.height, w, h)
    }

    /// Open a file and remember ownership for the cleanup of an export that does not finish
    /// (including overflow paths).
    pub fn create(&self, path: &str) -> crate::Result<out::Out<'_>> {
        if let Some(sink) = self.sink {
            if self.job.options.strict_footage {
                return Ok(out::Out::Mem {
                    path: path.to_owned(),
                    cur: Default::default(),
                    delivery: out::Delivery::AfterSuccess(&self.pending),
                    budget: self.job.options.sink_budget,
                });
            }
            return Ok(out::create(sink, self.job.options.sink_budget, path));
        }
        // The footage policy never authorizes truncating a deliverable.
        let policy = self.write_policy();
        if policy != out::Policy::Shared {
            // Only the old file is certain here: the new size is an estimate.
            self.written().ensure_room(path, 0)?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if policy == out::Policy::Strict && self.output.format.is_movie() {
            return self.written().movie(path, self.output.format == OutputFormat::Uncompressed);
        }
        self.written().stream(path, policy)
    }

    /// How new files on disk are protected. A timeline pre-render already writes to a private
    /// folder; a sequence that skips existing frames shares its folder with other exports.
    fn write_policy(&self) -> out::Policy {
        if self.job.options.staged_timeline {
            out::Policy::Direct
        } else if self.job.settings.skip_existing && self.job.output.format.is_sequence() {
            out::Policy::Shared
        } else {
            out::Policy::Strict
        }
    }

    /// Before an image sequence renders its first frame: fail when the frames it will replace are
    /// more than the free space of the output folder can hold copies of. When Use Storage Overflow
    /// can redirect frames, where each one goes is only known once it is encoded, so nothing is
    /// refused here and each frame is checked as it is written.
    pub fn check_replacement_room(&self, first_frame: i64, frames: u64) -> crate::Result<()> {
        if self.sink.is_some() || self.write_policy() == out::Policy::Shared || self.can_overflow() {
            return Ok(());
        }
        let mut originals = 0u64;
        for k in 0..frames {
            let path = effectcraft_project::render_queue::sequence_path(self.job.path, first_frame.saturating_add(k as i64));
            if let Ok(meta) = std::fs::symlink_metadata(path)
                && meta.is_file()
            {
                originals = originals.saturating_add(meta.len());
            }
        }
        if originals == 0 {
            return Ok(());
        }
        let folder = std::path::Path::new(self.job.path).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        self.written().ensure_room_for(folder, originals)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn replacement_bytes(&self, folder: &std::path::Path) -> Option<u64> {
        self.written().replacement_bytes(folder)
    }

    fn written(&self) -> std::sync::MutexGuard<'_, out::Written> {
        self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn write_frame(&self, path: &str, data: &[u8]) -> crate::Result<u64> {
        let _span = crate::sequence_census::span(self.png_census, "write");
        use std::io::Write;
        // Placement can call the storage provider. Recheck Stop after it
        // returns, before a shared sequence file can become visible.
        if self.output.format.is_sequence() && self.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(crate::ExportError::Cancelled);
        }
        let mut file = if self.sink.is_some() {
            self.create(path)?
        } else {
            let policy = self.write_policy();
            if policy != out::Policy::Shared {
                // A frame that replaces one needs room for its bytes and a copy of the old frame.
                self.written().ensure_room(path, data.len() as u64)?;
            }
            match policy {
                // A frame another export finished first counts as skipped, not as an error.
                out::Policy::Shared => return self.written().shared_frame(path, data),
                // A finished frame takes its real name at once; only a replacement waits.
                out::Policy::Strict => return self.written().strict_frame(path, data),
                out::Policy::Direct => {}
            }
            match self.written().frame(path, policy, data)? {
                Some(file) => file,
                None => return Ok(data.len() as u64),
            }
        };
        file.write_all(data).map_err(crate::io)?;
        file.finish()
    }

    /// All writers have closed and even the last frame passed strict checks.
    pub fn publish_replacements(&self) -> crate::Result<()> {
        self.written().publish(self.job.options.stop)?;
        if let Some(sink) = self.sink {
            // A receiver cannot recall a download. Commit the entire module
            // after the final stop check and release the lock before callbacks.
            for (path, bytes) in self.pending.take() {
                sink(&path, bytes);
            }
        }
        Ok(())
    }

    pub fn remove_written_outputs(&self) -> Option<String> {
        self.written().remove()
    }

    /// Whether Skip Existing finds `path` already written: at its own place or, with Use Storage
    /// Overflow, in any overflow folder (checked before a frame is placed, so a skipped frame
    /// reserves no quota).
    pub fn frame_exists(&self, path: &str) -> bool {
        if out::exists(self.sink, path) {
            return true;
        }
        if !self.job.settings.storage_overflow {
            return false;
        }
        let Some(name) = std::path::Path::new(path).file_name() else { return false };
        self.job.options.overflow.iter().any(|dir| out::exists(self.sink, &std::path::Path::new(dir).join(name).to_string_lossy()))
    }

    /// Streamed movies and animations need a destination before their final length is known.
    /// Estimate the payload, allowing for headers and per-frame container records. This is
    /// advisory: variable-rate encoders and muxing can exceed the estimate. When no folder has room
    /// for all of it, a full output volume still redirects to a folder with any room.
    pub fn place_stream(&self, w: u32, h: u32, frames: u64, fps: f64, with_audio: bool) -> String {
        if self.options.storage.is_none() || !self.settings.storage_overflow {
            return self.path.to_string();
        }
        let bytes = stream_bytes(self.output, w, h, frames, fps, with_audio);
        // The estimate can exceed the real size. When neither the output volume nor an overflow
        // folder has room for all of it, ask for one byte: a full volume still redirects to a
        // folder with any space.
        self.fit(self.path, bytes).unwrap_or_else(|| self.place(self.path, 1))
    }

    /// Where a file goes: `path`, or (Use Storage Overflow) the first overflow folder with room
    /// for `bytes` when the quota hook says the output volume is full.
    pub fn place(&self, path: &str, bytes: u64) -> String {
        self.fit(path, bytes).unwrap_or_else(|| path.to_string())
    }

    /// Whether Use Storage Overflow can send a file elsewhere: it is on, the host has a quota and
    /// there is a folder to redirect to.
    fn can_overflow(&self) -> bool {
        self.job.settings.storage_overflow && self.job.options.storage.is_some() && !self.job.options.overflow.is_empty()
    }

    /// Room `path` needs for `bytes` of new output. A file that exists is replaced through a
    /// recovery journal beside it, which holds the new bytes and then a copy of the old ones, so
    /// the old file's size counts too. A sequence that skips existing frames never replaces one.
    fn room_needed(&self, path: &str, bytes: u64) -> u64 {
        if self.sink.is_some() || self.write_policy() == out::Policy::Shared {
            return bytes;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => bytes.saturating_add(meta.len()),
            _ => bytes,
        }
    }

    /// `path` or the first overflow folder with room for `bytes`; `None` when none has room.
    fn fit(&self, path: &str, bytes: u64) -> Option<String> {
        let Some(q) = self.job.options.storage else { return Some(path.to_string()) };
        if !self.job.settings.storage_overflow || q.has_room(path, self.room_needed(path, bytes)) {
            return Some(path.to_string());
        }
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        for dir in &self.job.options.overflow {
            let p = std::path::Path::new(dir).join(&name).to_string_lossy().to_string();
            if q.has_room(&p, self.room_needed(&p, bytes)) {
                self.overflowed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(p.clone());
                return Some(p);
            }
        }
        None
    }

    /// Write the render log next to the output, as the Log setting asks. Returns its path.
    /// A requested sink log must fit a successful job's budget; a failed job's
    /// diagnostic is best effort and must not replace the render failure.
    pub fn write_log(&self, result: &Result<crate::Report, crate::ExportError>, seconds: f64, timing: Option<&RenderTiming>) -> crate::Result<Option<String>> {
        let level = self.job.options.log;
        // Errors Only: a log for failures (a user stop is not an error).
        if level == RenderLog::ErrorsOnly && matches!(result, Ok(_) | Err(crate::ExportError::Cancelled)) {
            return Ok(None);
        }
        let comp = self.comp();
        let path = log_path(self.job.path);
        let mut s = String::new();
        s.push_str("EffectCraft Render Log\n");
        s.push_str(&format!("Item: {}\n", if self.job.options.label.is_empty() { "(render)" } else { &self.job.options.label }));
        s.push_str(&format!("Output: {}\n", self.job.path));
        match result {
            Ok(r) => s.push_str(&format!("Result: Done ({} frames, {}×{}, {} bytes) in {seconds:.2} s\n", r.frames, r.width, r.height, r.bytes)),
            Err(e) => s.push_str(&format!("Result: Failed\nError: {e}\n")),
        }
        if let Some(c) = self.choice().filter(|_| self.passed_through.get().is_none()) {
            s.push_str(&format!("Renderer: {}\n", describe_choice(&c)));
        }
        if let Some(t) = timing {
            // (a failed job has no frame count: the line says what ran before it stopped)
            let line = if result.is_err() { t.summary_of_unfinished("failed") } else { t.summary() };
            s.push_str(&format!(
                "Timing: {line}
"
            ));
        }
        if self.backend() == crate::JobRenderer::Gpu
            && let Some(GpuLimit { frames: n, reason: why, .. }) = &*self.gpu_frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            s.push_str(&format!("GPU frames rendered at once: {n} ({why})\n"));
        }
        let over = self.overflowed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !over.is_empty() {
            s.push_str(&format!("Storage overflow: {} file(s) written to overflow folders (first: {})\n", over.len(), over[0]));
        }
        if level != RenderLog::ErrorsOnly {
            s.push_str("\nRender Settings:\n");
            for (k, v) in self.job.settings.describe(comp) {
                s.push_str(&format!("  {k}: {v}\n"));
            }
            s.push_str("\nOutput Module:\n");
            for (k, v) in self.job.output.describe() {
                s.push_str(&format!("  {k}: {v}\n"));
            }
        }
        if let (RenderLog::PlusPerFrameInfo, Some(ft), Some(c)) = (level, &self.frame_times, comp) {
            let mut v = ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            v.sort_by_key(|(i, _)| *i);
            s.push_str("\nFrames:\n");
            let f0 = self.job.settings.first_frame(c);
            for (i, secs) in v {
                let t = self.job.settings.frame_time(c, i);
                s.push_str(&format!("  Frame {} ({:.3} s): rendered in {:.1} ms\n", f0 + i as i64, t.seconds(), secs * 1000.0));
            }
        }
        if let (Some(sink), Some(budget)) = (self.sink, self.job.options.sink_budget) {
            return match budget.reserve_log(s.len() as u64) {
                Ok(()) => {
                    sink(&path, s.into_bytes());
                    Ok(Some(path))
                }
                Err(_) if result.is_err() => Ok(None),
                Err(e) => Err(crate::io(format!("cannot write render log {path}: {e}"))),
            };
        }
        // A diagnostic log is independent of the render, even on failure.
        #[cfg(unix)]
        if self.sink.is_none() && !self.written().reserve_log(&path, self.write_policy()) {
            log::warn!(target: "effectcraft_export", "Skipped render log {path}: its folder is in use by another export or cannot be reserved");
            return Ok(None);
        }
        if let Err(error) = out::write_diagnostic(self.sink, &path, s.as_bytes()) {
            log::warn!(target: "effectcraft_export", "Skipped render log {path}: {error}");
            return Ok(None);
        }
        Ok(Some(path))
    }
}

/// The encoder that ran. A software fallback bitrate never describes an active quality trial.
fn describe_encoder(om: &OutputModule, hardware: Option<&Result<crate::hardware::Receipt, String>>) -> String {
    use effectcraft_project::render_queue::WebmVideoCodec;
    let rate = |om: &OutputModule| match om.codec.rate_control {
        effectcraft_project::render_queue::RateControlMode::Bitrate => format!("{} kbps", om.bitrate_kbps),
        effectcraft_project::render_queue::RateControlMode::Quality if matches!(hardware, Some(Ok(_))) => format!("requested quality {}", om.codec.quality),
        effectcraft_project::render_queue::RateControlMode::Quality => format!("constant quality {}", om.codec.quality),
    };
    let mut label = om.format.label().to_string();
    if let Some(Ok(receipt)) = hardware
        && let Some((scale, q)) = receipt.quality_point
    {
        let profile = if om.format == OutputFormat::H264 { "High" } else { om.codec.profile.label() };
        return format!("{label}, profile {profile}, {scale} {q}/1000, {}", receipt.summary());
    }
    let settings = match om.format {
        OutputFormat::H264 => format!(", {} kbps", om.bitrate_kbps),
        OutputFormat::Hevc | OutputFormat::Av1 => format!(", profile {}, {}", om.codec.profile.label(), rate(om)),
        OutputFormat::ProRes => format!(", profile {}", om.effective_prores_profile().label()),
        OutputFormat::ExrSequence => format!(", {}, {}", om.exr_compression_label(), om.exr_bit_depth.label()),
        // (WebM carries VP9 or AV1: the log names the one that is written)
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Av1 => {
            label = "WebM (AV1 + Opus)".to_string();
            format!(", profile {}, {}", om.codec.profile.label(), rate(om))
        }
        OutputFormat::WebM => format!(", {:?}{}", om.webm_codec, if om.webm_bitrate { format!(", {} kbps", om.bitrate_kbps) } else { String::new() }),
        _ => String::new(),
    };
    match hardware {
        Some(Ok(receipt)) => format!("{label}{settings}, {}", receipt.summary()),
        Some(Err(why)) => format!("{label}{settings}, built-in software encoder (hardware encoding was not used: {why})"),
        None => format!("{label}{settings}, built-in software encoder (not a hardware encoder)"),
    }
}

/// The render log's account of a job's compositor: which, why, and what was measured.
pub(crate) fn describe_choice(c: &Choice) -> String {
    let name = match c.renderer {
        crate::JobRenderer::Gpu => "GPU Acceleration",
        crate::JobRenderer::Cpu => "Software Rendering",
    };
    let ms = |v: Option<f64>| v.map_or_else(|| "n/a".to_string(), |v| format!("{v:.1} ms/frame"));
    if c.gpu_ms.is_none() && c.cpu_ms.is_none() {
        format!("{name} ({})", c.why)
    } else {
        format!("{name} ({}: GPU {}, CPU {})", c.why, ms(c.gpu_ms), ms(c.cpu_ms))
    }
}

/// Weave two fields: the dominant field's lines (even lines when `upper_first`) from `first`.
pub(crate) fn interleave(first: Image, second: &Image, upper_first: bool) -> Image {
    let mut out = first;
    let w = out.width as usize;
    for y in 0..out.height as usize {
        let from_first = (y % 2 == 0) == upper_first;
        if !from_first && y < second.height as usize && second.width as usize == w {
            out.data[y * w..(y + 1) * w].copy_from_slice(&second.data[y * w..(y + 1) * w]);
        }
    }
    out
}

/// Remove `t`/`l`/`b`/`r` pixels from the edges (negative values add transparent pixels).
fn crop(img: Image, t: i32, l: i32, b: i32, r: i32) -> Image {
    let (w, h) = crop_extent(&img, (t, l, b, r));
    img.into_crop(i64::from(l), i64::from(t), w, h)
}

pub(crate) fn crop_extent(img: &Image, (t, l, b, r): (i32, i32, i32, i32)) -> (u32, u32) {
    let w = (img.width as i32).saturating_sub(l).saturating_sub(r).max(1) as u32;
    let h = (img.height as i32).saturating_sub(t).saturating_sub(b).max(1) as u32;
    (w, h)
}

pub(crate) fn needs_box((cw, ch): (u32, u32), (w, h): (u32, u32)) -> bool {
    cw > w.saturating_mul(2) && ch > h.saturating_mul(2)
}

/// The crop's extent controls the prefilter and the interpolation phase.
/// Keep a materialized small crop for zooms so its larger source can die
/// before the destination is allocated. Identity resizes never filter.
fn cropped_bicubic(img: &Image, edges: (i32, i32, i32, i32), (w, h): (u32, u32)) -> Option<effectcraft_raster::BicubicCrop<'_>> {
    let (t, l, _, _) = edges;
    let (cw, ch) = crop_extent(img, edges);
    let area = |x: u32, y: u32| u64::from(x) * u64::from(y);
    if (cw, ch) == (w, h) || needs_box((cw, ch), (w, h)) || area(cw, ch) < area(img.width, img.height).min(area(w, h)) {
        return None;
    }
    img.bicubic_crop_sampler((l, t), (cw, ch), (w, h))
}

/// Always resize from the cropped source, including each independent ladder rung.
pub(crate) fn resize_output(img: &Image, w: u32, h: u32, quality: ResizeQuality) -> Image {
    match quality {
        ResizeQuality::Low => effectcraft_raster::warp::resample(img, w, h),
        ResizeQuality::High => bicubic(img, w, h),
    }
}

/// Bicubic resize (Resize Quality: High).
fn bicubic(src: &Image, w: u32, h: u32) -> Image {
    // Shrinking a lot: bilinear with its box pre-filter first, then bicubic for the last step.
    if needs_box((src.width, src.height), (w, h)) {
        let mid = effectcraft_raster::warp::resample(src, w * 2, h * 2);
        return bicubic(&mid, w, h);
    }
    src.resize_bicubic(w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn stream_quota_follows_active_rates_and_tracks() {
        let estimate = |om: &OutputModule, audio| stream_bytes(om, 640, 480, 300, 30.0, audio);
        let mut om = OutputModule::for_format(OutputFormat::WebM);
        let quality = estimate(&om, false);
        om.bitrate_kbps *= 2;
        assert_eq!(estimate(&om, false), quality, "quality mode ignores the inactive bitrate");
        om.webm_bitrate = true;
        let targeted = estimate(&om, false);
        om.bitrate_kbps *= 2;
        assert!(estimate(&om, false) > targeted);
        assert!(estimate(&om, true) > estimate(&om, false));
        let rgb = estimate(&om, false);
        om.channels = Channels::Rgba;
        assert!(estimate(&om, false) > rgb);
        assert_eq!(stream_bytes(&om, 640, 480, u64::MAX, 30.0, true), u64::MAX);
    }

    /// Re-rendering over existing frames fails before it renders a frame when the volume cannot hold
    /// copies of them, and a frame that does not fit is refused untouched.
    #[test]
    fn replacing_existing_frames_checks_the_free_space_of_the_volume() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("f_[#####].png");
        let frame = |k| dir.path().join(format!("f_{k:05}.png"));
        for k in 0..3 {
            std::fs::write(frame(k), [k as u8; 100]).unwrap();
        }
        let p = Project::default();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: pattern.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        // Three frames of 100 bytes: their copies need 300.
        cx.written().with_free_space(|_| Some(299));
        let error = cx.check_replacement_room(0, 3).unwrap_err().to_string();
        assert!(error.contains("not enough free space") && error.contains("300"), "{error}");
        cx.check_replacement_room(0, 2).unwrap();
        cx.check_replacement_room(3, 5).unwrap();
        cx.written().with_free_space(|_| Some(300));
        cx.check_replacement_room(0, 3).unwrap();
        // One frame needs its copy and its new bytes: 100 + 20.
        cx.written().with_free_space(|_| Some(119));
        let error = cx.write_frame(frame(0).to_str().unwrap(), &[9; 20]).unwrap_err().to_string();
        assert!(error.contains("not enough free space"), "{error}");
        assert_eq!(std::fs::read(frame(0)).unwrap(), [0u8; 100]);
        cx.written().with_free_space(|_| Some(120));
        assert_eq!(cx.write_frame(frame(0).to_str().unwrap(), &[9; 20]).unwrap(), 20);
        assert_eq!(std::fs::read(frame(0)).unwrap(), [0u8; 100], "a replacement waits for publication");
        // A new frame replaces nothing.
        assert_eq!(cx.write_frame(frame(7).to_str().unwrap(), &[1; 20]).unwrap(), 20);
        drop(cx);
        // A job that skips existing frames never replaces one.
        let shared = RenderSettings { skip_existing: true, ..Default::default() };
        let job = Job { settings: &shared, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(|_| Some(0));
        cx.check_replacement_room(0, 3).unwrap();
    }

    /// A sequence over existing frames on a full volume is not refused before it renders when Use
    /// Storage Overflow can redirect its frames; they then land in the overflow folder.
    #[test]
    fn a_full_volume_does_not_refuse_a_sequence_that_overflow_can_redirect() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings, StorageQuota};
        use effectcraft_render::NoFootage;
        struct PrimaryFull;
        impl StorageQuota for PrimaryFull {
            fn has_room(&self, path: &str, _: u64) -> bool {
                !std::path::Path::new(path).parent().is_some_and(|folder| folder.ends_with("primary"))
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let (primary, overflow) = (tmp.path().join("primary"), tmp.path().join("overflow"));
        std::fs::create_dir_all(&primary).unwrap();
        let old = primary.join("f_00000.png");
        std::fs::write(&old, [0u8; 100]).unwrap();
        let pattern = primary.join("f_[#####].png");
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let p = Project::default();
        let options = crate::JobOptions { storage: Some(&PrimaryFull), overflow: vec![overflow.to_str().unwrap().into()], ..Default::default() };
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: pattern.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options,
        };
        let full = |folder: &std::path::Path| Some(if folder.ends_with("primary") { 0 } else { u64::MAX });
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        cx.check_replacement_room(0, 1).unwrap();
        let path = cx.place(old.to_str().unwrap(), 20);
        assert!(std::path::Path::new(&path).starts_with(&overflow), "{path}");
        assert_eq!(cx.write_frame(&path, &[9; 20]).unwrap(), 20);
        assert_eq!(std::fs::read(&old).unwrap(), [0u8; 100]);
        drop(cx);
        // With nowhere to redirect to, the same volume is refused before the first frame.
        let off = RenderSettings { storage_overflow: false, ..Default::default() };
        let job = Job { settings: &off, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        assert!(cx.check_replacement_room(0, 1).is_err());
        let options = crate::JobOptions { storage: Some(&PrimaryFull), ..Default::default() };
        let job = Job { settings: &settings, options, ..job };
        let cx = Cx::new(&job);
        cx.written().with_free_space(full);
        assert!(cx.check_replacement_room(0, 1).is_err());
    }

    #[test]
    fn export_shares_exactly_the_layers_whose_switches_stay_the_same() {
        use effectcraft_color::Label;
        use effectcraft_project::{ItemKind, LayerSource, build, render_queue::RenderSettings};
        use effectcraft_time::FrameRate;

        let mut p = Project::default();
        let mut comp = Comp::new(8, 8, FrameRate::new(24, 1), Tick::from_seconds_f64(1.0));
        for (effects, solo) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut layer = build::layer(&mut p, &comp, "Layer", LayerSource::Null, (8, 8), None);
            layer.switches.effects = effects;
            layer.switches.solo = solo;
            comp.layers.push(layer);
        }
        let id = p.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        for effects in [EffectsMode::Current, EffectsMode::AllOn, EffectsMode::AllOff] {
            for solo in [CurrentOrOff::Current, CurrentOrOff::AllOff] {
                let export = render_project(&p, &RenderSettings { effects, solo, ..Default::default() }, None);
                for (before, after) in p.comp(id).unwrap().layers.iter().zip(export.comp(id).unwrap().layers.iter()) {
                    let mut expected = before.clone();
                    expected.switches.effects = effects == EffectsMode::AllOn || (effects == EffectsMode::Current && before.switches.effects);
                    expected.switches.solo = solo == CurrentOrOff::Current && before.switches.solo;
                    assert_eq!(after, &expected);
                    assert_eq!(std::ptr::eq(before, after), before == after);
                }
            }
        }
    }

    #[test]
    fn best_settings_borrow_matching_comps_and_isolate_only_real_overrides() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::{ColorDepth, RenderSettings};
        use effectcraft_project::{ItemKind, render_templates::builtin_render_settings};
        use effectcraft_time::FrameRate;

        let mut source = Project::default();
        source.settings.bit_depth = BitDepth::Bpc16;
        let comp = Comp::new(17, 9, FrameRate::new(24, 1), Tick::from_seconds_f64(1.0));
        let main = source.add_item("Main", Label::Red, None, ItemKind::Comp(comp.clone().into()));
        let nested = source.add_item("Nested", Label::Red, None, ItemKind::Comp(comp.into()));
        let best = builtin_render_settings().into_iter().find(|s| s.name == "Best Settings").unwrap();
        let output = OutputModule::default();
        let mut source = Arc::new(source);
        {
            let job = Job {
                project: &source,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp: main,
                settings: &best,
                output: &output,
                path: "unused.png",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { project_snapshot: Some(&source), ..Default::default() },
            };
            let cx = Cx::new(&job);
            assert!(Arc::ptr_eq(&cx.project, &source), "matching Best Settings should not copy the queue or project");
            drop(cx);
            let mut other = (*source).clone();
            other.settings.bit_depth = BitDepth::Bpc32;
            let changed = RenderSettings { motion_blur: false, ..best.clone() };
            let mut blurred = other.clone();
            blurred.comp_mut(main).unwrap().enable_motion_blur = true;
            let overridden = Job { project: &blurred, settings: &changed, ..job };
            {
                let live = Cx::new(&overridden);
                let candidate = live.history_candidate();
                assert!(!live.comp().unwrap().enable_motion_blur);
                assert!(std::ptr::eq(live.comp().unwrap(), candidate.comp().unwrap()));
            }
            let derived = Job { project: &other, settings: &best, ..overridden };
            let other_cx = Cx::new(&derived);
            assert!(!Arc::ptr_eq(&other_cx.project, &source));
            assert_eq!(*other_cx.project, other, "an inherited owner must never override the job's actual project");
        }
        Arc::make_mut(&mut source).comp_mut(nested).unwrap().enable_frame_blending = false;
        Arc::make_mut(&mut source).comp_mut(nested).unwrap().enable_motion_blur = false;
        let original = (*source).clone();
        for frame_blending in SwitchOverride::ALL {
            for motion_blur_mode in SwitchOverride::ALL {
                for motion_blur in [true, false] {
                    for color_depth in ColorDepth::ALL {
                        let settings = RenderSettings { frame_blending, motion_blur_mode, motion_blur, color_depth, ..Default::default() };
                        let actual = render_project(&source, &settings, Some(&source));
                        let mut eager = (*source).clone();
                        eager.settings.bit_depth = color_depth.resolve(source.settings.bit_depth);
                        for id in [main, nested] {
                            let c = eager.comp_mut(id).unwrap();
                            if frame_blending != SwitchOverride::Current {
                                c.enable_frame_blending = frame_blending == SwitchOverride::OnForChecked;
                            }
                            if !motion_blur || motion_blur_mode != SwitchOverride::Current {
                                c.enable_motion_blur = motion_blur && motion_blur_mode == SwitchOverride::OnForChecked;
                            }
                            let before = source.comp(id).unwrap();
                            assert_eq!(std::ptr::eq(actual.comp(id).unwrap(), before), *c == *before);
                        }
                        assert_eq!(&*actual, &eager);
                        assert_eq!(Arc::ptr_eq(&actual, &source), eager == *source);
                    }
                }
            }
        }
        assert_eq!(*source, original);
    }

    #[test]
    fn weave_reuses_the_first_field_and_keeps_rows_the_second_cannot_supply() {
        for upper_first in [true, false] {
            for (w, h) in [(2, 5), (2, 3), (1, 5)] {
                let first = Image::filled(2, 5, [1.0; 4]);
                let storage = first.data.as_ptr();
                let mut second = Image::new(w, h);
                for (i, p) in second.data.iter_mut().enumerate() {
                    *p = [i as f32 + 2.0; 4];
                }
                let out = interleave(first, &second, upper_first);
                assert_eq!(out.data.as_ptr(), storage);
                for (i, p) in out.data.iter().enumerate() {
                    let y = i / 2;
                    let replace = (y % 2 == 1) == upper_first && w == 2 && y < h as usize;
                    assert_eq!(*p, if replace { second.data[i] } else { [1.0; 4] });
                }
            }
        }
    }

    fn overridden(vars: &[&str]) -> bool {
        let Some(var) = vars.iter().find(|v| std::env::var_os(v).is_some()) else { return false };
        println!("SKIPPED: {var} is set, so the job's renderer or frame count is not its own");
        true
    }

    /// #3724 review: the log names the profile and codec that are written: alpha promotes ProRes
    /// to 4444, and WebM with AV1 says AV1 (not VP9).
    #[test]
    fn the_encoder_description_names_what_is_written() {
        use effectcraft_project::render_queue::{Channels, ProResProfile, WebmVideoCodec};
        let mut om = OutputModule { format: OutputFormat::ProRes, prores_profile: ProResProfile::Hq, channels: Channels::Rgb, ..OutputModule::default() };
        let hq = describe_encoder(&om, None);
        assert!(hq.contains(ProResProfile::Hq.label()) && !hq.contains("4444"), "{hq}");
        om.channels = Channels::Rgba;
        let alpha = describe_encoder(&om, None);
        assert!(alpha.contains(ProResProfile::P4444.label()) && !alpha.contains(ProResProfile::Hq.label()), "{alpha}");
        let mut web = OutputModule { format: OutputFormat::WebM, webm_codec: WebmVideoCodec::Av1, ..OutputModule::default() };
        let av1 = describe_encoder(&web, None);
        assert!(av1.starts_with("WebM (AV1 + Opus)") && !av1.contains("VP9") && av1.contains("profile"), "{av1}");
        web.webm_codec = WebmVideoCodec::Vp9;
        let vp9 = describe_encoder(&web, None);
        assert!(vp9.starts_with("WebM (VP9 + Opus)") && !vp9.contains("AV1"), "{vp9}");
    }

    #[test]
    fn accepted_quality_is_distinct_from_the_fallback_rate() {
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        let confirmed = Ok(crate::hardware::Receipt {
            description: "hardware encoder: VideoToolbox".into(),
            traffic: Default::default(),
            quality_point: Some(("VT quality", 825)),
        });
        let active = describe_encoder(&om, Some(&confirmed));
        assert!(active.contains("VT quality 825/1000") && !active.contains("kbps"), "{active}");
        om.codec.profile = effectcraft_project::render_queue::CodecProfile::Main10;
        let deep = describe_encoder(&om, Some(&confirmed));
        assert!(deep.contains(om.codec.profile.label()) && deep != active, "{deep}");
        let fallback = describe_encoder(&om, Some(&Err("quality unavailable".into())));
        assert!(fallback.contains("quality unavailable") && fallback.contains("built-in software"), "{fallback}");
    }

    /// Dither may round a colour up while alpha rounds down; premultiplied colour stays at or
    /// below the written alpha at every pixel.
    #[test]
    fn dithered_premultiplied_colour_never_exceeds_alpha() {
        let v = 100.25 / 255.0;
        let img = Image::filled(64, 64, [v, v, v, v]);
        let px = img.to_rgba8_premultiplied_dithered();
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])), "a colour byte is above its alpha");
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 100));
        let plain = img.packed(Pack::Premultiplied);
        assert!(plain.as_chunks::<4>().0.iter().all(|p| *p == [100, 100, 100, 100]));
        let invalid = Image::filled(1, 1, [1.0, 0.5, 0.0, f32::NAN]);
        assert_eq!(invalid.to_rgba8_premultiplied_dithered(), [0; 4]);
        assert_eq!(invalid.packed(Pack::Premultiplied), [0; 4]);
    }

    /// Frames `0..n` through [`map_frames`] with `cap`, recording the most running at once.
    fn run_capped(n: u64, cap: Option<usize>) -> (Vec<u64>, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = map_frames(
            (0..n).collect(),
            cap,
            |k| {
                let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(c, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(2));
                now.fetch_sub(1, Ordering::SeqCst);
                k
            },
            |k, img| {
                assert_eq!(k, img);
                k * 10
            },
        );
        (out, max.load(Ordering::SeqCst))
    }

    #[test]
    fn frames_render_in_parallel_once_the_gpu_stops() {
        // Every frame after the GPU stopped falls back to the CPU: the cap no longer applies.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let (live, now, max) = (AtomicBool::new(true), AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames_while(
                (0..24).collect(),
                Inflight { gpu: Some(1), cpu: None },
                || live.load(Ordering::SeqCst),
                |k| {
                    if k == 1 {
                        live.store(false, Ordering::SeqCst);
                    }
                    let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                    if k >= 2 {
                        max.fetch_max(c, Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                    k * 10
                },
                |_, v| v,
            )
        });
        assert_eq!(out, (0..24).map(|k| k * 10).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) > 1, "frames after the GPU stopped ran one at a time");
    }

    #[test]
    fn capped_frames_keep_their_order() {
        let want: Vec<u64> = (0..40).map(|k| k * 10).collect();
        for cap in [None, Some(1), Some(3)] {
            assert_eq!(run_capped(40, cap).0, want, "cap {cap:?}");
        }
    }

    #[test]
    fn gpu_frames_in_flight_respect_the_cap() {
        // #879: every frame of a batch rendered on the GPU at once and exhausted VRAM.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        pool.install(|| {
            for cap in [1, 3] {
                let (out, max) = run_capped(30, Some(cap));
                assert_eq!(out.len(), 30);
                assert!(max <= cap, "cap {cap}: {max} frames ran at once");
            }
        });
    }

    #[test]
    fn a_cap_above_the_frame_count_renders_them_all() {
        let (out, max) = run_capped(2, Some(8));
        assert_eq!(out, vec![0, 10]);
        assert!(max <= 2);
        assert!(run_capped(0, Some(3)).0.is_empty());
    }

    #[test]
    fn cap_one_on_a_single_thread_does_not_deadlock() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let (out, max) = pool.install(|| run_capped(10, Some(1)));
        assert_eq!(out.len(), 10);
        assert_eq!(max, 1);
        // Nested parallelism inside a frame (as the renderer has) on one thread.
        let out = pool.install(|| map_frames((0..6).collect(), Some(2), |k| (0..4u64).into_par_iter().map(|i| i + k).sum::<u64>(), |_, v| v));
        assert_eq!(out, (0..6).map(|k| 6 + 4 * k).collect::<Vec<_>>());
    }

    #[test]
    fn a_failing_frame_does_not_hold_up_the_rest() {
        let out = map_frames((0..9).collect(), Some(1), |k| if k == 3 { Err(k) } else { Ok(k) }, |_, r| r);
        assert_eq!(out.iter().filter(|r| r.is_err()).count(), 1);
        assert_eq!(out.len(), 9);
        assert_eq!(out[8], Ok(8));
        // A panicking frame propagates once and leaves no slot behind: the next batch runs.
        let r = std::panic::catch_unwind(|| map_frames((0..6).collect(), Some(2), |k| if k == 2 { panic!("frame {k}") } else { k }, |_, k| k));
        assert!(r.is_err());
        assert_eq!(run_capped(6, Some(2)).0.len(), 6);
    }

    #[test]
    fn encoding_is_not_capped_with_the_render() {
        // Only the GPU render is serialised: a window of frames encodes in parallel.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames(
                (0..8).collect(),
                Some(1),
                |k| k,
                |k, _| {
                    let c = now.fetch_add(1, Ordering::SeqCst) + 1;
                    max.fetch_max(c, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                    k
                },
            )
        });
        assert_eq!(out, (0..8).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) > 1, "encodes ran one at a time");
    }

    /// An accelerator that renders nothing itself (the tests only check whether frames are capped).
    pub(super) struct NoAccel;
    impl effectcraft_render::Accelerator for NoAccel {
        fn name(&self) -> String {
            "none".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    #[test]
    fn software_only_projects_are_not_capped() {
        // Review of #879: an accelerator alone capped Software Only projects, which render on the CPU.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        for (gpu, want) in [(false, None), (true, Some(GPU_INFLIGHT_DEFAULT))] {
            let mut p = Project::default();
            p.settings.gpu_acceleration = gpu;
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            if std::env::var_os(GPU_INFLIGHT_ENV).is_none() {
                assert_eq!(Cx::new(&job).gpu_cap(), want, "gpu acceleration {gpu}");
            } else {
                assert_eq!(Cx::new(&job).gpu_cap().is_some(), gpu);
            }
        }
        let p = Project::default();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        assert_eq!(Cx::new(&job).gpu_cap(), None, "no accelerator");
    }

    /// #3706: a project that asks for the GPU but renders in a session without an accelerator (the
    /// headless CLI without `--gpu`) said "the project's renderer": the log gives the real reason.
    /// With an accelerator the log names the adapter.
    #[test]
    fn the_log_says_why_a_gpu_project_renders_on_the_cpu_and_on_which_adapter() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        let describe = |gpu: bool, with_accel: bool| {
            let mut p = Project::default();
            p.settings.gpu_acceleration = gpu;
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: if with_accel { Some(&accel) } else { None },
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            cx.choice().map(|c| cx.describe(&c))
        };
        assert_eq!(describe(true, false).as_deref(), Some("Software Rendering (no GPU compositor is attached to this session)"));
        assert_eq!(describe(false, true).as_deref(), Some("Software Rendering (the project's renderer)"));
        assert_eq!(describe(false, false).as_deref(), Some("Software Rendering (the project's renderer)"));
        // A GPU project with an accelerator measures first; the adapter shows once it chose.
        assert_eq!(describe(true, true), None);
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(164.5), cpu_ms: Some(115.6), why: "measured on the first frames" });
        assert_eq!(
            cx.timing(1.0, 1).renderer,
            "Software Rendering (measured on the first frames: GPU 164.5 ms/frame, CPU 115.6 ms/frame); attached GPU adapter: none"
        );
    }

    /// An accelerator that renders the frames before `gpu_until`, each only once another frame
    /// has lost the device, and loses the device on the first later frame (which falls back).
    struct LostWhileRendering {
        lost: AtomicBool,
        gpu_until: Tick,
    }
    impl effectcraft_render::Accelerator for LostWhileRendering {
        fn name(&self) -> String {
            "lost".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
            if t >= self.gpu_until {
                self.lost.store(true, Ordering::Relaxed);
                return None;
            }

            // Bounded: with a single render thread the sibling never runs meanwhile
            let waited = Instant::now();
            while !self.lost.load(Ordering::Relaxed) && waited.elapsed().as_secs() < 10 {
                std::thread::yield_now();
            }
            Some(Image::new(16, 8))
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn available(&self) -> bool {
            !self.lost.load(Ordering::Relaxed)
        }
    }

    /// #3732 review: a GPU job whose device becomes unavailable after it started keeps its
    /// initial choice and attached adapter as such and reports the frames that fell back apart.
    /// Two frames are in flight: frame 0 renders on the GPU while frame 1 loses the device.
    #[test]
    fn a_gpu_lost_after_the_start_is_reported_apart_from_the_initial_choice() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(12.0 / 25.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let sink: &crate::Sink = &|_: &str, _: Vec<u8>| {};
        let export = |renderer: Option<Backend>, gpu_until: Tick| {
            let accel = LostWhileRendering { lost: AtomicBool::new(false), gpu_until };
            let shared = Mutex::new(renderer);
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: cid,
                settings: &settings,
                output: &output,
                path: "/l/f_[#####].png",
                sink: Some(sink),
                nested_switches: true,
                options: crate::JobOptions { renderer: Some(&shared), gpu_frames: Some(2), ..Default::default() },
            };
            crate::export(&job, &mut |_| true).expect("export").timing
        };

        let chosen = export(Some(Backend::Gpu), Tick::from_seconds_f64(0.5 / 25.0));
        let measured = std::env::var_os(RENDERER_ENV).is_none().then(|| export(None, Tick(0)));

        assert_eq!(chosen.renderer, "GPU Acceleration (as the queue item's first output module); attached GPU adapter: lost");
        assert_eq!((chosen.gpu_fallback_frames, chosen.frames), (11, 12), "frame 0 rendered on the GPU before the loss counted");
        let line = chosen.summary();
        assert!(line.contains("Initial compositor: GPU Acceleration"), "{line}");
        assert!(line.contains("Later GPU fallback: 11 of 12 frames rendered on the CPU after the GPU became unavailable"), "{line}");
        // Lost while Auto measures: the job picks the CPU and the GPU's measured frames are dropped.
        // The device is gone from the first frame (gpu_until is zero), so the probe reports the
        // warm-up loss itself rather than a measurement, and no GPU timing is claimed.
        if let Some(measured) = measured {
            assert!(
                measured.renderer.starts_with("Software Rendering (GPU unavailable after warm-up: GPU n/a, CPU ")
                    && measured.renderer.ends_with(" ms/frame); attached GPU adapter: lost"),
                "{}",
                measured.renderer
            );
            assert_eq!(measured.gpu_fallback_frames, 0, "{}", measured.summary());
        }
    }

    #[test]
    fn a_one_off_exports_caches_take_the_budget_it_is_given() {
        // #3941: a one-off export's own caches had 512 MiB each whatever the memory budget; the
        // session's budget for an export's caches comes with the job now.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let p = Project::default();
        for (given, want) in [(None, CACHE_BUDGET), (Some(1500 << 20), 1500 << 20)] {
            let job = Job {
                project: &p,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: effectcraft_project::ItemId(0),
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { cache_budget: given, ..Default::default() },
            };
            let cx = Cx::new(&job);
            for r in [crate::JobRenderer::Gpu, crate::JobRenderer::Cpu] {
                assert_eq!(cx.caches.of(r).budget(), want, "{given:?} {r:?}");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn automatic_probe_keeps_only_the_selected_pictures_source_records() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::disk_cache::DiskCache;
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = p.add_item("Probe", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let job = Job {
            project: &p,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::PngSequence),
            path: "probe_[#####].png",
            expr: None,
            footage: &effectcraft_render::NoFootage,
            accel: Some(&NoAccel),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, kept: Some(&disk), ..Default::default() },
        };
        for indices in [vec![24], (0..12).collect()] {
            let cx = Cx::new(&job);
            *cx.choice.lock().unwrap() = None;
            let kept = cx.kept.get().unwrap();
            let mut prior = ReadFiles::default();
            prior.mark_partial();
            kept.note(23, prior);
            let selected = cx.probe(
                &indices,
                &|k, on| {
                    let mut files = ReadFiles::default();
                    if on == crate::JobRenderer::Gpu {
                        files.mark_unkeyed();
                    }
                    kept.note(k, files);
                    on
                },
                None,
            );
            assert!(kept.files(23).unwrap().is_partial(), "discarded timing draws must preserve earlier dependencies");
            assert!(kept.files(24).is_none());
            assert_eq!(selected.is_empty(), indices.len() == 1);
            for k in 0..12 {
                let winner = selected.iter().find(|(index, _)| *index == k);
                let actual = kept.files(k).map(|files| files.is_unkeyed());
                assert_eq!(actual, winner.map(|(_, on)| *on == crate::JobRenderer::Gpu), "frame {k}");
            }
            // A path without read tracking must not inherit a prior known-empty record.
            kept.note(0, ReadFiles::default());
            let (_, observed) = kept.probe_draw(0, || ());
            assert!(observed.is_none());
            assert!(kept.self_contained(0));
        }
    }

    #[test]
    fn movie_transfer_receipt_separates_mapped_leases_from_owned_copies_on_a_warm_device() {
        use effectcraft_render::MovieTraffic;
        let start = MovieTraffic { host_copy_bytes: 512, map_bytes: 512, map_requests: 1, ..Default::default() };
        let end = MovieTraffic { map_requests: 2, map_bytes: 1536, leased_bytes: 1024, ..start };
        let text = movie_transfers(start, end).unwrap();
        assert!(text.contains("host copies 0 B") && text.contains("mapped leases 1024 B"));
        assert!(text.contains("spanning 1024 B"));
        assert!(movie_transfers(end, end).is_none());
        assert!(movie_transfers(end, start).is_none());
    }

    /// A resumed sequence can start with one or two missing frames. Once emitted, their
    /// compositor must also be used by every later batch and the item's other output modules.
    #[test]
    fn a_small_first_batch_settles_the_renderer_before_emitting_frames() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let (live, gone) = (NoAccel, GoneAccel);
        for (accel, stopped) in [(&live as &dyn effectcraft_render::Accelerator, false), (&gone, true)] {
            for n in [1, 2] {
                let shared = Mutex::new(None);
                let job = Job {
                    project: &p,
                    footage: &effectcraft_render::NoFootage,
                    expr: None,
                    accel: Some(accel),
                    comp: cid,
                    settings: &settings,
                    output: &output,
                    path: "/r/f_[#####].png",
                    sink: None,
                    nested_switches: true,
                    options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
                };
                let short = RenderSettings {
                    time_span: crate::render_queue::TimeSpan::Custom { start: Tick::ZERO, end: Tick::from_seconds_f64(0.2) },
                    ..Default::default()
                };
                let short_shared = Mutex::new(None);
                let short_job = Job { settings: &short, options: crate::JobOptions { renderer: Some(&short_shared), ..Default::default() }, ..job };
                let short_cx = Cx::new(&short_job);
                let expected = if stopped { crate::JobRenderer::Cpu } else { crate::JobRenderer::Gpu };
                assert_eq!(short_cx.render_frames(vec![0], |_, on| on, |_, on| on), vec![expected]);
                assert_eq!(Cx::new(&short_job).backend(), expected);
                let cx = Cx::new(&job);
                let empty = cx.render_frames(Vec::new(), |_, on| on, |_, on| on);
                assert!(empty.is_empty());
                assert_eq!(cx.choice(), None, "skipped batches do not choose");
                // A memory-limited window still measures, before any pixels are emitted. Which
                // compositor wins is timing; every frame must follow the one chosen.
                let first = cx.render_frames((0..n).collect(), |_, on| on, |_, on| on);
                assert_eq!(first.len(), n as usize);
                let chosen = first[0];
                if stopped {
                    assert_eq!(chosen, crate::JobRenderer::Cpu, "a stopped accelerator is no choice");
                }
                assert!(first.iter().all(|on| *on == chosen), "{first:?}");
                let backend = if chosen == crate::JobRenderer::Cpu { Backend::Cpu } else { Backend::Gpu };
                assert_eq!(*shared.lock().unwrap(), Some(backend), "settled before any pixels are emitted");
                let later = cx.render_frames((n..12).collect(), |_, on| on, |_, on| on);
                assert!(later.iter().all(|on| *on == chosen), "{later:?}");
                assert_eq!(Cx::new(&job).backend(), chosen, "the next output module follows");
            }
        }
    }

    /// An accelerator that has stopped for good: every frame falls back to the CPU.
    struct GoneAccel;
    impl effectcraft_render::Accelerator for GoneAccel {
        fn name(&self) -> String {
            "gone".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn available(&self) -> bool {
            false
        }
    }

    /// A GPU identifies a picture by its luma. It returns a failed map for frame 4 and
    /// malformed planes for frame 8. Both must fall back at their own times.
    #[test]
    fn gop_planes_follow_nonadjacent_times_and_end_each_picture_once() {
        use effectcraft_project::render_queue::{OutputModule, RenderSettings};
        use effectcraft_raster::yuv::Planes;
        use effectcraft_render::{Accelerator, NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        #[derive(Default)]
        struct Device {
            ended: AtomicUsize,
            requests: AtomicUsize,
        }

        impl Accelerator for Device {
            fn name(&self) -> String {
                "indexed".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
                Some(Image::filled(16, 8, if t == FrameRate::FPS_25.tick_of(4) { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] }))
            }
            fn comp_frame_yuv420(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick, _: [f32; 3], _: Yuv420) -> Option<Pending420<'_>> {
                self.requests.fetch_add(1, Ordering::Relaxed);
                let index = FrameRate::FPS_25.frame_at(t);
                Some(Pending420::new(move || match index {
                    4 => None,
                    8 => Some(Frame420::Bits8(Planes::default())),
                    _ => Some(Frame420::Bits8(Planes { y: vec![64 + index as u8; 128], u: vec![128; 32], v: vec![128; 32] })),
                }))
            }
            fn frame_end(&self) {
                self.ended.fetch_add(1, Ordering::Relaxed);
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        // Device deliberately returns different bytes at each requested time.
        // Give those times different picture keys even with GOP reuse enabled.
        use effectcraft_project::{Keyframe, LayerSource, Value, build};
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(16, 8, rate, Tick::from_seconds_f64(1.0));
        let mut card = build::layer(&mut project, &comp, "Indexed", LayerSource::Shape, (16, 8), None);
        card.props.prop_mut("transform/opacity").unwrap().keys =
            [0, 4, 8, 12].map(|k| Keyframe::new(rate.tick_of(k), Value::Scalar(100.0 - k as f64))).to_vec();
        comp.layers.push(card);
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        for kept in [None, Some(cache.as_ref())] {
            let device = Device::default();
            let gpu = Mutex::new(Some(Backend::Gpu));
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::Hevc),
                path: "out.mp4",
                expr: None,
                footage: &NoFootage,
                accel: Some(&device),
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { renderer: Some(&gpu), kept, strict_footage: true, ..Default::default() },
            };
            let cx = Cx::new(&job);
            let packed = cx.gpu_gop_planes_for(None);
            assert_eq!(packed, kept.is_none());
            assert!(!cx.gpu_gop_planes_for(Some("0".as_ref())));
            // Also exercise persistent-cache exclusion when the scheduler
            // supplies a packed request despite the early exclusion.
            let input = Input::Yuv420(Yuv420::default());
            let pictures = block_on(cx.gop_frames(cx.comp().unwrap(), vec![0, 4, 8, 12], (Channels::Rgb, 16, 8), input, true));
            let y: Vec<_> = pictures
                .into_iter()
                .map(|p| match p {
                    Pixels::Yuv420(_, Frame420::Bits8(p)) => p.y[0],
                    _ => panic!("expected eight-bit planes"),
                })
                .collect();
            assert_eq!(device.ended.load(Ordering::Relaxed), 4);
            if kept.is_some() {
                assert_eq!(device.requests.load(Ordering::Relaxed), 0);
                assert_eq!(y, [16, 235, 16, 16]);
            } else {
                assert_eq!(device.requests.load(Ordering::Relaxed), 4);
                assert_eq!(y, [64, 235, 16, 76]);

                // Start undecided without mutating process-wide environment.
                // The valid-range luma at index zero differs from the CPU.
                let auto = Cx::new(&job);
                *auto.choice.lock().unwrap() = None;
                let packed = auto.gpu_gop_planes_for(None);
                device.requests.store(0, Ordering::Relaxed);
                let frames = block_on(auto.gop_frames(auto.comp().unwrap(), vec![0, 4, 8, 12], (Channels::Rgb, 16, 8), input, packed));
                assert!(device.requests.load(Ordering::Relaxed) > 0, "Auto never tried packed GPU planes");
                let y: Vec<_> = frames
                    .into_iter()
                    .map(|p| match p {
                        Pixels::Yuv420(_, Frame420::Bits8(p)) => p.y[0],
                        _ => panic!("expected eight-bit planes"),
                    })
                    .collect();
                assert_eq!(auto.choice().unwrap().renderer, crate::JobRenderer::Cpu);
                assert_eq!(y, [16; 4]);
                assert!(!auto.gpu_gop_planes_for(None));
            }
        }
    }

    #[test]
    fn movie_byte_pack_retries_a_short_alpha_plane_before_encoding() {
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_raster::yuv::Planes;
        use effectcraft_render::{Accelerator, NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        #[derive(Default)]
        struct Device {
            ended: AtomicUsize,
        }

        impl Accelerator for Device {
            fn name(&self) -> String {
                "coverage".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
                assert_eq!(t, FrameRate::FPS_25.tick_of(4));
                Some(Image::filled(17, 7, [0.0, 0.0, 0.0, 0.5]))
            }
            fn comp_frame_movie8(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick, to: MoviePack, _: bool) -> Option<MovieBytes> {
                assert!(matches!(to, MoviePack::Vp9Alpha(_)));
                let n = FrameRate::FPS_25.frame_at(t);
                let p = Planes { y: vec![64; 119], u: vec![128; 36], v: vec![128; 36] };
                Some(MovieBytes::Vp9Alpha(p, vec![n as u8; if n == 4 { 118 } else { 119 }]))
            }
            fn frame_end(&self) {
                self.ended.fetch_add(1, Ordering::Relaxed);
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        let comp = Comp::new(17, 7, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::WebM);
        output.channels = Channels::Rgba;
        let gpu = Mutex::new(Some(Backend::Gpu));
        let device = Device::default();
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "out.webm",
            expr: None,
            footage: &NoFootage,
            accel: Some(&device),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { renderer: Some(&gpu), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let frames = block_on(cx.gop_frames(cx.comp().unwrap(), vec![2, 4, 9], (Channels::Rgba, 17, 7), Input::Rgba8, true));
        let [Pixels::Vp9Alpha(_, a), Pixels::Rgba(retry), Pixels::Vp9Alpha(_, b)] = &frames[..] else { panic!("expected only one retry") };
        assert_eq!((a[0], retry[3], b[0]), (2, 128, 9));
        assert_eq!(device.ended.load(Ordering::Relaxed), frames.len());
    }

    /// A bad packed frame must go back through the float converter at the same time.
    /// A byte RGB retry would lose the two adjacent greys in the fallback picture.
    #[test]
    fn deep_movie_and_gop_frames_retry_only_invalid_main10_planes() {
        use effectcraft_project::render_queue::{CodecProfile, RenderSettings};
        use effectcraft_raster::yuv::Planes;
        use effectcraft_render::{Accelerator, NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        #[derive(Default)]
        struct Device {
            ended: AtomicUsize,
            retries: Mutex<Vec<u64>>,
        }
        impl Accelerator for Device {
            fn name(&self) -> String {
                "Main10".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
                self.retries.lock().unwrap().push(FrameRate::FPS_25.frame_at(t) as u64);
                let mut img = Image::filled(16, 8, [0.500, 0.500, 0.500, 1.0]);
                img.data[1] = [0.501, 0.501, 0.501, 1.0];
                Some(img)
            }
            fn comp_frame_yuv420(&self, _: &Renderer, _: effectcraft_project::ItemId, _: Tick, _: [f32; 3], _: Yuv420) -> Option<Pending420<'_>> {
                panic!("deep input must never request byte RGB")
            }
            fn comp_frame_main10(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick, _: [f32; 3]) -> Option<Pending420<'_>> {
                let k = FrameRate::FPS_25.frame_at(t);
                if k == 1 {
                    return None;
                }
                Some(Pending420::new(move || {
                    let mut p = Planes { y: vec![90 + k as u16; 128], u: vec![512; 32], v: vec![512; 32] };
                    match k {
                        2 => return None,
                        3 => return Some(Frame420::Bits8(Planes { y: vec![16; 128], u: vec![128; 32], v: vec![128; 32] })),
                        4 => p.u.clear(),
                        5 => p.y[127] = 941,
                        6 => p.v[31] = 63,
                        _ => {}
                    }
                    Some(Frame420::Bits10(p))
                }))
            }
            fn frame_end(&self) {
                self.ended.fetch_add(1, Ordering::Relaxed);
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        project.settings.bit_depth = BitDepth::Bpc32;
        let comp = Comp::new(16, 8, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.profile = CodecProfile::Main10;
        let device = Device::default();
        let gpu = Mutex::new(Some(Backend::Gpu));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: Some(&device),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { renderer: Some(&gpu), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, 16, 8);
        let input = Input::Main10 { share_with_gop: false };
        let check = |picture: &Pixels, k: u64| {
            let Pixels::Yuv420(to, Frame420::Bits10(p)) = picture else { panic!("lost depth") };
            assert!(!to.dither);
            if (1..=6).contains(&k) {
                assert!(p.y[0] < p.y[1]);
            } else {
                assert_eq!(p.y[0], 90 + k as u16);
            }
        };
        let frames = block_on(cx.movie_frames(comp, (0..8).collect(), &Held::new(), size, input));
        assert_eq!(frames.len(), 8);
        for (k, p) in frames.iter().enumerate() {
            check(p, k as u64);
        }
        let indices = [0, 2, 5, 7];
        let gop = block_on(cx.gop_frames(comp, indices.to_vec(), size, input, true));
        assert_eq!(gop.len(), indices.len());
        for (p, k) in gop.iter().zip(indices) {
            check(p, k);
        }
        let mut retries = device.retries.lock().unwrap();
        retries.sort_unstable();
        assert_eq!(*retries, [1, 2, 2, 3, 4, 5, 5, 6]);
        assert_eq!(device.ended.load(Ordering::Relaxed), frames.len() + gop.len());
        drop(retries);
        let mut sent = Vec::new();
        cx.send_planes(comp, &indices, &Held::new(), (16, 8), input, |k, picture| {
            check(&picture, k);
            sent.push(k);
            true
        })
        .unwrap();
        assert_eq!(sent.as_slice(), &indices);
        assert_eq!(device.ended.load(Ordering::Relaxed), frames.len() + gop.len() + indices.len());
    }

    #[test]
    fn nv12_maps_and_copies_require_limited_codes_through_the_last_chroma_byte() {
        for dither in [true, false] {
            let format = SurfaceFormat::Nv12 { dither };
            let size = (130, 64);
            let pixels = 130 * 64;
            let mut bytes = vec![16; pixels * 3 / 2];
            bytes[pixels - 1] = 235;
            bytes[pixels] = 240;
            let accepted = |data: &[u8]| {
                let lease = effectcraft_render::SurfaceLease { format, size, storage: Box::new(data.to_vec()) };
                assert_eq!(valid_surface(&lease, format, size), valid_surface_bytes(data, format, size));
                valid_surface(&lease, format, size)
            };
            assert!(accepted(&bytes));
            assert!(!accepted(&bytes[1..]));
            for (index, code) in [(0, 15), (4096, 255), (pixels - 1, 236), (pixels, 15), (bytes.len() - 1, 241)] {
                let mut invalid = bytes.clone();
                invalid[index] = code;
                assert!(!accepted(&invalid));
            }
        }
    }

    #[test]
    fn mapped_main10_requires_tight_matching_geometry_and_high_aligned_limited_codes() {
        let format = SurfaceFormat::P010Le;
        let valid = |size, words: &[u16]| {
            let bytes = words.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
            valid_surface(&effectcraft_render::SurfaceLease { format, size, storage: Box::new(bytes) }, format, (4, 2))
        };
        let mut words = [512u16 << 6; 12];
        words[7] = 940 << 6;
        words[11] = 960 << 6;
        assert!(valid((4, 2), &words));
        assert!(!valid((2, 4), &words));
        assert!(!valid((4, 2), &words[..11]));
        for (index, bad) in [(7, 941 << 6), (8, 63 << 6), (11, 961 << 6), (9, 512), (0, (512 << 6) | 1)] {
            let mut changed = words;
            changed[index] = bad;
            assert!(!valid((4, 2), &changed));
        }
    }

    /// A map can fail with later frames already submitted. Their planes still belong to
    /// those frames, and only the failed one should take the ordinary rendering path.
    #[test]
    fn packed_frames_overlap_in_order_and_shrink_to_one_under_pressure() {
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_time::FrameRate;
        struct Maps {
            busy: AtomicUsize,
            high: AtomicUsize,
            pressed: AtomicBool,
        }
        impl effectcraft_render::Accelerator for Maps {
            fn name(&self) -> String {
                "maps".into()
            }
            fn frame_memory(&self) -> Option<FrameMemory> {
                Some(FrameMemory { budget: 1024, peak: 256, frame: 100, reserve: if self.pressed.load(Ordering::Relaxed) { 768 } else { 0 } })
            }
            fn yuv420_slots(&self, _: u32, _: u32, _: Yuv420, budget: u64) -> usize {
                (budget / 200).min(3) as usize
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, _: Tick) -> Option<Image> {
                None
            }
            fn comp_frame_yuv420(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick, _: [f32; 3], _: Yuv420) -> Option<Pending420<'_>> {
                let active = self.busy.fetch_add(1, Ordering::Relaxed) + 1;
                self.high.fetch_max(active, Ordering::Relaxed);
                Some(Pending420::new(move || {
                    self.busy.fetch_sub(1, Ordering::Relaxed);
                    let k = (t.seconds() * 25.0).round() as u8;
                    if k == 4 {
                        return None;
                    }
                    let mut v = vec![128; 32];
                    if k == 15 {
                        v[31] = 241;
                    }
                    Some(Frame420::Bits8(effectcraft_raster::yuv::Planes { y: vec![16 + k; 128], u: vec![128; 32], v }))
                }))
            }
            fn comp_frame_surface(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                t: Tick,
                _: [f32; 3],
                format: SurfaceFormat,
            ) -> Option<Pending420<'_, effectcraft_render::SurfaceLease>> {
                let k = FrameRate::FPS_25.frame_at(t) as u8;
                if matches!(k, 7 | 10 | 13 | 15) {
                    return None;
                }
                // Keep frame markers inside video range except for the two
                // deliberate map and copy failures below.
                let mut bytes = vec![16 + k; 192];
                if k == 12 {
                    bytes[127] = 236;
                }
                Some(Pending420::new(move || Some(effectcraft_render::SurfaceLease { format, size: (16, 8), storage: Box::new(bytes) })))
            }
            fn comp_frame_surface_copy(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                t: Tick,
                _: [f32; 3],
                _: SurfaceFormat,
            ) -> Option<Pending420<'_, Vec<u8>>> {
                let k = FrameRate::FPS_25.frame_at(t) as u8;
                matches!(k, 10 | 13).then(|| {
                    Pending420::new(move || {
                        let mut bytes = vec![16 + k; 192];
                        if k == 13 {
                            bytes[191] = 241;
                        }
                        Some(bytes)
                    })
                })
            }
            fn comp_frame_resized_surface(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                t: Tick,
                _: [f32; 3],
                format: SurfaceFormat,
                resize: SurfaceResize,
            ) -> Option<Pending420<'_, effectcraft_render::SurfaceLease>> {
                let k = FrameRate::FPS_25.frame_at(t) as u8;
                assert_eq!(resize.quality, ResizeQuality::High);
                let size = resize.size;
                let bytes = (size.0 * size.1 * 3 / 2) as usize;
                (k != 7 && k != 9)
                    .then(|| Pending420::new(move || Some(effectcraft_render::SurfaceLease { format, size, storage: Box::new(vec![16 + k; bytes]) })))
            }
            fn comp_frame_resized_yuv420(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                t: Tick,
                _: [f32; 3],
                conversion: Conversion420,
                resize: SurfaceResize,
            ) -> Option<Pending420<'_>> {
                assert!(matches!(conversion, Conversion420::Rgb8(Yuv420 { codes: Codes420::EightMean, dither: false })));
                let k = FrameRate::FPS_25.frame_at(t) as u8;
                let (w, h) = resize.size;
                let y = (w * h) as usize;
                let c = (w.div_ceil(2) * h.div_ceil(2)) as usize;
                Some(Pending420::new(move || {
                    // Malformed middle map must retry that frame alone.
                    let len = if k == 7 { y - 1 } else { y };
                    Some(Frame420::Bits8(effectcraft_raster::yuv::Planes { y: vec![k; len], u: vec![128; c], v: vec![128; c] }))
                }))
            }
            fn comp_frame_resized_surface_copy(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                t: Tick,
                _: [f32; 3],
                _: SurfaceFormat,
                resize: SurfaceResize,
            ) -> Option<Pending420<'_, Vec<u8>>> {
                let k = FrameRate::FPS_25.frame_at(t) as u8;
                let len = (resize.size.0 * resize.size.1 * 3 / 2) as usize;
                (k == 9).then(|| Pending420::new(move || Some(vec![16 + k; len])))
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }
        let maps = Maps { busy: AtomicUsize::new(0), high: AtomicUsize::new(0), pressed: AtomicBool::new(false) };
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::H264));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let shared = Mutex::new(Some(Backend::Gpu));
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&maps),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/h/f.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        for pressed in [false, true] {
            maps.pressed.store(pressed, Ordering::Relaxed);
            let out = cx.yuv420_frames(
                comp,
                (0..12).collect(),
                (16, 8),
                PlaneSource::Rgb8(Yuv420::default()),
                (
                    |p| {
                        let Pixels::Yuv420(_, Frame420::Bits8(p)) = p else { panic!("wrong depth") };
                        p.y[0] - 16
                    },
                    |k, _| {
                        assert_eq!(k, 4);
                        255
                    },
                ),
                |_| None,
            );
            assert_eq!(out, (0..12).map(|k| if k == 4 { 255 } else { k }).collect::<Vec<_>>());
            assert_eq!(maps.busy.load(Ordering::Relaxed), 0);
            let depth = cx.plane_window((16, 8), Yuv420::default()).0;
            assert_eq!(maps.high.swap(0, Ordering::Relaxed), depth);
            if pressed {
                assert_eq!(depth, 1);
            } else if cx.cpu_cap() != Some(1) {
                assert!(depth > 1);
            }
            // The first encoder handoff must happen with later maps still outstanding
            // when there is room, including on a single render worker.
            let held = Held::new();
            let mut sent = Vec::new();
            cx.send_planes(comp, &[6, 7, 8, 9], &held, (16, 8), Input::Yuv420(Yuv420::default()), |k, px| {
                if sent.is_empty() {
                    assert_eq!(maps.busy.load(Ordering::Relaxed) > 0, depth > 1);
                }
                let Pixels::Yuv420(_, Frame420::Bits8(p)) = &*px else { panic!("wrong depth") };
                assert_eq!(u64::from(p.y[0] - 16), k);
                sent.push(k);
                true
            })
            .unwrap();
            assert_eq!(sent, [6, 7, 8, 9]);
            assert!(held.last_picture(9).is_some());
            let input = Input::Surface { format: SurfaceFormat::Nv12 { dither: false }, lease: true };
            let mut sent = Vec::new();
            cx.send_planes(comp, &[6, 7, 8, 9, 10, 11], &Held::new(), (16, 8), input, |k, px| {
                let value = match &*px {
                    Pixels::Mapped(surface) if k != 7 && k != 10 => surface.bytes()[0] - 16,
                    Pixels::Surface(SurfaceFormat::Nv12 { dither: false }, bytes) if k == 10 => bytes[0] - 16,
                    Pixels::Yuv420(_, Frame420::Bits8(p)) if k == 7 => p.y[0] - 16,
                    _ => panic!("a single surface decline must retain planar acceleration"),
                };
                sent.push((k, u64::from(value)));
                true
            })
            .unwrap();
            assert_eq!(sent, [(6, 6), (7, 7), (8, 8), (9, 9), (10, 10), (11, 11)]);
            let mut retried = Vec::new();
            cx.send_planes(comp, &[12, 13, 14, 15, 16], &Held::new(), (16, 8), input, |k, px| {
                match px.as_ref() {
                    Pixels::Surface(format, bytes) if matches!(k, 12 | 13 | 15) => {
                        assert!(valid_surface_bytes(bytes, *format, (16, 8)));
                        retried.push(k);
                    }
                    Pixels::Mapped(surface) if k == 14 || k == 16 => assert_eq!(surface.bytes()[0], 16 + k as u8),
                    _ => panic!("incorrect GPU fallback at {k}"),
                }
                true
            })
            .unwrap();
            assert_eq!(retried, [12, 13, 15]);
            maps.high.store(0, Ordering::Relaxed);
        }

        // Strict footage lets this static comp prove a hold. The next
        // window must receive the very same picture, with its own indices.
        {
            let strict = Job { options: crate::JobOptions { strict_footage: true, renderer: Some(&shared), ..Default::default() }, ..job };
            let stream = Cx::new(&strict);
            let held = Held::new();
            let mut sent = Vec::new();
            for window in [[6, 7, 8], [9, 10, 11]] {
                stream
                    .send_plane_runs(comp, &window, &held, (16, 8), Input::Yuv420(Yuv420::default()), |indices, picture| {
                        sent.push((indices.to_vec(), Arc::clone(picture)));
                        true
                    })
                    .unwrap();
            }
            assert_eq!(sent.iter().map(|(indices, _)| indices.as_slice()).collect::<Vec<_>>(), [&[6, 7, 8][..], &[9, 10, 11][..]]);
            assert!(Arc::ptr_eq(&sent[0].1, &sent[1].1));
        }

        // A resized lease failure must render and resize that picture on its
        // own. The ordinary map and planar methods both produce 16x8 here.
        let mut output = OutputModule::for_format(OutputFormat::H264);
        output.resize.enabled = true;
        output.resize.width = 8;
        drop(cx);
        let job = Job { output: &output, ..job };
        let mut cx = Cx::new(&job);
        let format = SurfaceFormat::Nv12 { dither: false };
        let input = Input::Surface { format, lease: true };
        let source = cx.plane_source(input).unwrap();
        cx.gpu_planar_resize = GpuResize::Off;
        cx.gpu_fused_resize = GpuResize::Off;
        assert!(!cx.takes_picture(cx.comp().unwrap(), (8, 4), source));
        cx.gpu_fused_resize = GpuResize::Explicit;
        let comp = cx.comp().unwrap();
        assert!(!cx.takes_picture(comp, (8, 6), source));
        assert!(!cx.takes_picture(comp, (8, 4), source.planar()));
        let mut sent = Vec::new();
        cx.send_planes(comp, &[6, 7, 8], &Held::new(), (8, 4), input, |k, px| {
            match &*px {
                Pixels::Mapped(lease) if k != 7 => assert_eq!(u64::from(lease.bytes()[0]), 16 + k),
                Pixels::Surface(f, bytes) if k == 7 => {
                    assert_eq!(*f, format);
                    assert_eq!(bytes.len(), 8 * 4 * 3 / 2);
                }
                _ => panic!("wrong resized fallback for frame {k}"),
            }
            sent.push(k);
            true
        })
        .unwrap();
        assert_eq!(sent, [6, 7, 8]);
        cx.send_planes(comp, &[9], &Held::new(), (8, 4), input, |k, px| {
            let Pixels::Surface(f, bytes) = px.as_ref() else { panic!("lost resized copy") };
            assert_eq!(*f, format);
            assert_eq!(bytes.as_slice(), &[16 + k as u8; 8 * 4 * 3 / 2]);
            true
        })
        .unwrap();

        cx.gpu_fused_resize = GpuResize::Off;
        cx.gpu_planar_resize = GpuResize::Explicit;
        let comp = cx.comp().unwrap();
        let input = Input::Yuv420(Codes420::EightMean.into());
        let source = cx.plane_source(input).unwrap();
        assert!(cx.takes_picture(comp, (8, 4), source));
        assert!(!cx.takes_picture(comp, (8, 6), source));
        let mut seen = Vec::new();
        cx.send_planes(comp, &[6, 7, 8], &Held::new(), (8, 4), input, |k, px| {
            let Pixels::Yuv420(to, Frame420::Bits8(p)) = px.as_ref() else { panic!("lost resized planes") };
            assert_eq!(to.codes, Codes420::EightMean);
            assert_eq!((p.y.len(), p.u.len(), p.v.len()), (32, 8, 8));
            if k == 7 {
                assert!(p.y.iter().all(|&v| v >= 16));
            } else {
                assert_eq!(p.y.as_slice(), &[k as u8; 32]);
            }
            seen.push(k);
            true
        })
        .unwrap();
        assert_eq!(seen, [6, 7, 8]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn half_resize_uses_probed_planes_for_partial_words_or_refused_surface_slots() {
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_raster::yuv::Planes;
        struct Device(AtomicUsize, SurfaceFormat);
        impl effectcraft_render::Accelerator for Device {
            fn name(&self) -> String {
                "resized planes".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, _: Tick) -> Option<Image> {
                panic!("unexpected float readback");
            }
            fn probe_half_surface(&self, format: SurfaceFormat, resize: SurfaceResize) -> bool {
                assert_eq!(resize.size, (24, 10), "reject uncovered geometry before probing");
                self.1 == format
            }
            fn comp_frame_resized_surface(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                _: Tick,
                _: [f32; 3],
                _: SurfaceFormat,
                _: SurfaceResize,
            ) -> Option<Pending420<'_, effectcraft_render::SurfaceLease>> {
                self.0.fetch_add(1, Ordering::Relaxed);
                None
            }
            fn comp_frame_resized_surface_copy(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                _: Tick,
                _: [f32; 3],
                _: SurfaceFormat,
                _: SurfaceResize,
            ) -> Option<Pending420<'_, Vec<u8>>> {
                self.0.fetch_add(1, Ordering::Relaxed);
                None
            }
            fn comp_frame_resized_yuv420(
                &self,
                _: &Renderer,
                _: effectcraft_project::ItemId,
                _: Tick,
                _: [f32; 3],
                mode: Conversion420,
                resize: SurfaceResize,
            ) -> Option<Pending420<'_>> {
                let n = (resize.size.0 * resize.size.1) as usize;
                Some(Pending420::new(move || {
                    Some(match mode {
                        Conversion420::Rgb8(to) => {
                            assert!(to.dither);
                            assert_eq!(to.codes, Codes420::Eight);
                            Frame420::Bits8(Planes { y: vec![93; n], u: vec![120; n / 4], v: vec![144; n / 4] })
                        }
                        Conversion420::Main10 => Frame420::Bits10(Planes { y: vec![501; n], u: vec![510; n / 4], v: vec![530; n / 4] }),
                    })
                }))
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        for (width, format, attempts) in [
            (22, SurfaceFormat::Nv12 { dither: true }, 0),
            (24, SurfaceFormat::Nv12 { dither: true }, 2),
            (22, SurfaceFormat::P010Le, 2),
            (24, SurfaceFormat::P010Le, 2),
        ] {
            let mut p = Project::default();
            p.settings.gpu_acceleration = true;
            p.settings.bit_depth = BitDepth::Bpc32;
            let comp = Comp::new(width * 2, 20, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
            let id = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
            let mut output = OutputModule::for_format(OutputFormat::Hevc);
            output.resize.enabled = true;
            output.resize.width = width;
            let device = Device(AtomicUsize::new(0), format);
            let shared = Mutex::new(Some(Backend::Gpu));
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: Some(&device),
                comp: id,
                settings: &RenderSettings::default(),
                output: &output,
                path: "half.mp4",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
            };
            let mut cx = Cx::new(&job);
            cx.gpu_planar_resize = GpuResize::setting(None);
            let (bits, rejected) = if format == SurfaceFormat::P010Le { (10, 8) } else { (8, 10) };
            cx.gpu_fused_resize = GpuResize::setting(None);
            assert_eq!(cx.surface_lease((width, 10), bits, None), width == 24);
            assert!(!cx.surface_lease((width, 10), rejected, None), "probe rejected this conversion");
            assert!(!cx.surface_lease((width, 10), bits, Some("0".as_ref())));
            cx.gpu_fused_resize = GpuResize::Off;
            assert!(!cx.surface_lease((width, 10), bits, None));
            cx.gpu_fused_resize = GpuResize::Explicit;
            let comp = cx.comp().unwrap();
            let input = Input::Surface { format, lease: true };
            let size = (width, 10);
            let mut seen = Vec::new();
            cx.send_planes(comp, &[0], &Held::new(), size, input, |i, px| {
                let Pixels::Yuv420(_, planes) = px.as_ref() else { panic!("expected resized planes") };
                assert!(planes.fits(width, 10));
                match planes {
                    Frame420::Bits8(p) => assert!(format != SurfaceFormat::P010Le && p.y[0] == 93),
                    Frame420::Bits10(p) => assert!(format == SurfaceFormat::P010Le && p.y[0] == 501),
                }
                seen.push(i);
                true
            })
            .unwrap();
            assert_eq!(seen, [0]);
            assert_eq!(device.0.load(Ordering::Relaxed), attempts);
            let source = cx.plane_source(input).unwrap();
            assert!(!cx.takes_picture(comp, (width, 12), source));
            let mut other = output.clone();
            other.resize.lock_aspect = false;
            other.resize.height = 12;
            drop(cx);
            *shared.lock().unwrap() = Some(Backend::Cpu);
            let mut cpu = Cx::new(&job);
            cpu.gpu_fused_resize = GpuResize::Half;
            assert!(!cpu.surface_lease((width, 10), bits, None));
            drop(cpu);
            *shared.lock().unwrap() = Some(Backend::Gpu);
            let other_job = Job { output: &other, ..job };
            let mut other_cx = Cx::new(&other_job);
            other_cx.gpu_fused_resize = GpuResize::Explicit;
            assert!(!other_cx.surface_lease((width, 12), bits, None));
            other_cx.gpu_fused_resize = GpuResize::Off;
            other_cx.gpu_planar_resize = GpuResize::setting(None);
            let other_comp = other_cx.comp().unwrap();
            assert!(!other_cx.takes_picture(other_comp, (width, 12), source.planar()));
            assert!(!other_cx.ladder_resize_compatible(&output), "the second rung uses GPU resize");
            other_cx.gpu_planar_resize = GpuResize::setting(Some("0".as_ref()));
            assert!(other_cx.ladder_resize_compatible(&output));
        }
    }

    /// An accelerator whose planes come back converted to 4:2:0 after a short wait (the GPU).
    struct QuickPlanes {
        wait: std::time::Duration,
        planes: effectcraft_raster::yuv::Planes<u8>,
    }
    impl effectcraft_render::Accelerator for QuickPlanes {
        fn name(&self) -> String {
            "planes".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn comp_frame_yuv420(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick, _bg: [f32; 3], _to: Yuv420) -> Option<Pending420<'_>> {
            Some(Pending420::new(|| {
                std::thread::sleep(self.wait);
                Some(Frame420::Bits8(self.planes.clone()))
            }))
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
    }

    /// A near-empty comp as H.264 planes from a job that measures its compositor:
    /// `true` for the accelerator's planes, `convert` of the job for the frames it left.
    fn measured_h264(count: u64, accel: &dyn effectcraft_render::Accelerator, convert: impl Fn(&Cx) + Sync + Send) -> (Choice, Vec<bool>) {
        h264_window(count, count, accel, convert)
    }

    fn h264_window(count: u64, window: u64, accel: &dyn effectcraft_render::Accelerator, convert: impl Fn(&Cx) + Sync + Send) -> (Choice, Vec<bool>) {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::H264));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, effectcraft_time::FrameRate::FPS_25.tick_of(count as i64));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let shared = Mutex::new(None);
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/h/f.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { renderer: Some(&shared), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().expect("the comp").clone();
        let to = Yuv420::default();
        let fallback = |_, img: Image| {
            convert(&cx);
            (false, Input::Yuv420(to).pack(&cx, &comp, &img, Channels::Rgb, 16, 8))
        };
        let out = cx.yuv420_frames(&comp, (0..window).collect(), (16, 8), PlaneSource::Rgb8(to), (|p| (true, p), fallback), |pair| Some(&pair.1));
        let choice = cx.choice().expect("measured");
        let backend = if choice.renderer == crate::JobRenderer::Cpu { Backend::Cpu } else { Backend::Gpu };
        assert_eq!(*shared.lock().unwrap(), Some(backend));
        (choice, out.into_iter().map(|(gpu, _)| gpu).collect())
    }

    /// #3725: the GPU's H.264 frames come back converted to 4:2:0, so the CPU's frames are timed
    /// with their conversion too. A near-empty comp renders on the CPU in no time, but its
    /// frames convert slowly here: Auto must not pick the CPU on the render alone.
    #[test]
    fn auto_times_the_cpus_h264_frames_with_their_conversion() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        // The empty composition is limited-range black on both backends.
        let planes = effectcraft_raster::yuv::Planes { y: vec![16; 16 * 8], u: vec![128; 8 * 4], v: vec![128; 8 * 4] };
        let accel = QuickPlanes { wait: std::time::Duration::from_millis(10), planes };
        let (choice, out) = measured_h264(12, &accel, |_| std::thread::sleep(std::time::Duration::from_millis(200)));
        assert_eq!(choice.renderer, crate::JobRenderer::Gpu, "{choice:?}");
        assert!(choice.cpu_ms.is_some_and(|c| c >= 20.0), "the CPU's time left out its conversion: {choice:?}");
        // Every frame is encoded once: the CPU's measured frames are dropped, the GPU's kept.
        assert_eq!(out.len(), 12);
        assert!(out.iter().all(|planes| *planes), "{out:?}");
    }

    #[test]
    fn an_in_range_but_wrong_gpu_warmup_discards_every_gpu_trial_frame() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        let mut planes = effectcraft_raster::yuv::Planes { y: vec![16; 16 * 8], u: vec![128; 8 * 4], v: vec![128; 8 * 4] };
        *planes.v.last_mut().unwrap() += 2;
        let accel = QuickPlanes { wait: std::time::Duration::ZERO, planes };
        let (choice, out) = measured_h264(12, &accel, |_| std::thread::sleep(std::time::Duration::from_millis(10)));
        assert_eq!(choice.renderer, crate::JobRenderer::Cpu, "{choice:?}");
        assert_eq!(out, vec![false; 12]);
    }

    #[test]
    fn single_slot_releases_the_picture_before_drawing_the_reference() {
        let owner = Arc::new(());
        let check = Agreement { matches: &|_, _| panic!("no pair fits"), packed: &|pair: &(Arc<()>, Pixels)| Some(&pair.1) };
        let draw = |on, change| {
            assert_eq!(Arc::strong_count(&owner), 1);
            let v = if change && on == crate::JobRenderer::Gpu { 129 } else { 128 };
            let surface = Pixels::Surface(SurfaceFormat::Nv12 { dither: false }, vec![16, 16, 16, 16, 128, v]);
            (Arc::clone(&owner), surface)
        };
        assert!(check.sequential(|on| draw(on, false)));
        assert!(!check.sequential(|on| draw(on, true)));
    }

    #[test]
    fn one_picture_window_requires_matching_packed_warmups_before_timing() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        for (count, last, measured) in [(12, 128, true), (12, 129, false), (1, 128, false)] {
            let planes = effectcraft_raster::yuv::Planes { y: vec![16; 16 * 8], u: vec![128; 8 * 4], v: vec![last; 8 * 4] };
            let accel = QuickPlanes { wait: std::time::Duration::ZERO, planes };
            let (choice, output) = h264_window(count, 1, &accel, |_| {});
            assert_eq!(choice.gpu_ms.is_some() && choice.cpu_ms.is_some(), measured);
            if !measured {
                assert_eq!(choice.renderer, crate::JobRenderer::Cpu);
                assert_eq!(output, [false]);
            }
        }
    }

    #[test]
    fn narrow_probe_releases_each_pair_and_stops_on_the_first_moving_mismatch() {
        let owner = Arc::new(());
        let draw = |k, on| {
            assert!(Arc::strong_count(&owner) <= 2, "retained a previous pair");
            assert_ne!(k, 7, "continued past a mismatch");
            (Arc::clone(&owner), k == 8 && on == crate::JobRenderer::Gpu)
        };
        assert!(paired_probe(9, &[8, 7], draw, &|a, b| a.1 == b.1).is_none());
        assert_eq!(Arc::strong_count(&owner), 1);
    }

    #[test]
    fn two_picture_window_compares_before_timing_a_long_movie() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        for wrong in [false, true] {
            let mut planes = effectcraft_raster::yuv::Planes { y: vec![16; 16 * 8], u: vec![128; 8 * 4], v: vec![128; 8 * 4] };
            if wrong {
                *planes.v.last_mut().unwrap() += 2;
            }
            let accel = QuickPlanes { wait: std::time::Duration::ZERO, planes };
            let trials = AtomicUsize::new(0);
            let (choice, output) = h264_window(12, 2, &accel, |cx| {
                trials.fetch_add(usize::from(cx.choice().is_none()), Ordering::SeqCst);
            });
            assert_eq!(output, vec![choice.renderer == crate::JobRenderer::Gpu; 2]);
            if wrong {
                assert_eq!(choice.renderer, crate::JobRenderer::Cpu);
                assert_eq!(trials.load(Ordering::SeqCst), 1);
                assert!(choice.gpu_ms.is_none() && choice.cpu_ms.is_none());
            } else {
                assert!(choice.gpu_ms.is_some() && choice.cpu_ms.is_some());
            }
        }
    }

    #[test]
    fn short_movies_compare_one_pair_without_timing_or_repeating_the_selected_picture() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        for wrong in [false, true] {
            let mut planes = effectcraft_raster::yuv::Planes { y: vec![16; 16 * 8], u: vec![128; 8 * 4], v: vec![128; 8 * 4] };
            if wrong {
                *planes.u.last_mut().unwrap() += 2;
            }
            let accel = QuickPlanes { wait: std::time::Duration::ZERO, planes };
            let trials = AtomicUsize::new(0);
            let conversions = AtomicUsize::new(0);
            let (choice, output) = measured_h264(2, &accel, |cx| {
                trials.fetch_add(usize::from(cx.choice().is_none()), Ordering::SeqCst);
                conversions.fetch_add(1, Ordering::SeqCst);
            });
            assert_eq!(trials.load(Ordering::SeqCst), 1);
            assert_eq!(conversions.load(Ordering::SeqCst), if wrong { 2 } else { 1 });
            assert_eq!(output, vec![!wrong; 2]);
            assert!(choice.gpu_ms.is_none() && choice.cpu_ms.is_none());
        }
    }

    /// An accelerator that gives no planes leaves the conversion to the CPU whichever compositor
    /// renders: timing it with both would hide a clearly faster CPU behind Auto's margin.
    #[test]
    fn auto_leaves_out_a_conversion_both_compositors_need() {
        if overridden(&[RENDERER_ENV]) {
            return;
        }
        let timed = AtomicUsize::new(0);
        let (_, out) = measured_h264(12, &NoAccel, |cx| {
            timed.fetch_add(usize::from(cx.choice().is_none()), Ordering::SeqCst);
        });
        assert_eq!(timed.load(Ordering::SeqCst), 0, "frames converted while the compositors were timed");
        assert_eq!(out, vec![false; 12]);
    }

    #[test]
    fn a_job_that_chose_the_cpu_is_not_capped() {
        // #3335: the CPU's frame-parallel compositor is the point of choosing it; a GPU project
        // that measured the CPU faster must not keep rendering one frame at a time.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let accel = NoAccel;
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        if std::env::var_os(RENDERER_ENV).is_none() {
            assert_eq!(cx.choice(), None, "a GPU project measures first");
            assert!(cx.gpu_cap().is_some());
        }
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(117.0), cpu_ms: Some(68.0), why: "measured on the first frames" });
        assert_eq!(cx.backend(), crate::JobRenderer::Cpu);
        assert_eq!(cx.gpu_cap(), None);
        assert_eq!(cx.renderer().active_accel().map(|a| a.name()), None, "CPU frames don't use the accelerator");
        assert_eq!(describe_choice(&cx.choice().unwrap()), "Software Rendering (measured on the first frames: GPU 117.0 ms/frame, CPU 68.0 ms/frame)");
    }

    #[test]
    fn auto_cpu_frames_fit_half_the_free_memory() {
        // #1615: 16 threads at 1378 MiB a frame (a GTX 1050 Ti user's comp) with 10 GiB free
        // render 3 frames at once, not 16.
        assert_eq!(auto_cpu_frames(Some(1378 << 20), Some(10 << 30), 16), Some(3));
        assert_eq!(auto_cpu_frames(Some(1 << 28), Some(64 << 30), 16), Some(16), "at most one per thread");
        assert_eq!(auto_cpu_frames(Some(4 << 30), Some(2 << 30), 16), Some(1), "at least one");
        assert_eq!(auto_cpu_frames(Some(1 << 30), Some(0), 8), Some(1));
        assert_eq!(auto_cpu_frames(Some(1 << 20), Some(u64::MAX), 0), Some(1));
        // Unknown: not capped, as before.
        assert_eq!(auto_cpu_frames(None, Some(8 << 30), 16), None);
        assert_eq!(auto_cpu_frames(Some(1 << 30), None, 16), None);
        assert_eq!(auto_cpu_frames(Some(0), Some(8 << 30), 16), None);
    }

    #[test]
    fn a_job_that_chose_the_cpu_after_measuring_the_gpu_caps_its_frames() {
        // #1615: a GPU project that measured the CPU faster rendered one frame per thread at
        // once, so a heavy comp ran out of RAM (an exit without an error, 0.23.1 on Windows).
        // Its frames now fit half the free memory at the GPU's measured size per frame.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let reads = AtomicUsize::new(0);
        let free = || {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(6u64 << 30)
        };
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&free), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.inflight().cpu, None, "nothing measured yet");
            let c = cx.comp().unwrap();
            cx.frame_on(c, 0, crate::JobRenderer::Gpu);
            assert_eq!(cx.inflight().cpu, None, "the GPU renders: its own cap holds");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "the free memory is read only for CPU frames");
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(1417.3), cpu_ms: Some(655.8), why: "measured on the first frames" });
            assert_eq!(cx.inflight(), Inflight { gpu: None, cpu: Some(3) }, "3 GiB of 6 GiB free at 1 GiB a frame");
            assert_eq!(cx.inflight().cpu, Some(3));
            assert_eq!(reads.load(Ordering::SeqCst), 1, "settled once per job");
        });
        // Without a free-memory reading the job renders uncapped, as before.
        let job = Job { options: Default::default(), ..job };
        let cx = Cx::new(&job);
        cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
        cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
        assert_eq!(cx.inflight().cpu, None);
    }

    #[test]
    fn the_cpu_cap_reads_free_memory_after_admission_sampled_it() {
        // The sample batch admission took before the job's caches and batch were allocated
        // must not size the CPU frames: they settle on a fresh reading.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let reads = AtomicUsize::new(0);
        let free = || Some(if reads.fetch_add(1, Ordering::SeqCst) == 0 { 64u64 << 30 } else { 4 << 30 });
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&free), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.free_memory(), Some(64 << 30), "admission's sample");
            assert_eq!(cx.free_memory(), Some(64 << 30), "sampled once");
            cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
            assert_eq!(cx.inflight().cpu, Some(2), "half of the 4 GiB free now, at 1 GiB a frame");
        });
    }

    #[test]
    fn admission_may_use_a_recent_reading_but_the_cpu_cap_reads_fresh() {
        // A reader that answers from a recent reading serves admission only: the CPU cap reads
        // `free_memory`, whatever the recent reading says.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 2 << 30, frame: 1 << 30, reserve: 0 });
        let recent = || Some(64u64 << 30);
        let fresh = || Some(4u64 << 30);
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { free_memory: Some(&fresh), recent_free_memory: Some(&recent), ..Default::default() },
        };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build().unwrap();
        pool.install(|| {
            let cx = Cx::new(&job);
            assert_eq!(cx.free_memory(), Some(64 << 30), "admission's reader");
            cx.frame_on(cx.comp().unwrap(), 0, crate::JobRenderer::Gpu);
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: Some(2.0), cpu_ms: Some(1.0), why: "measured on the first frames" });
            assert_eq!(cx.inflight().cpu, Some(2), "half of the 4 GiB read fresh, at 1 GiB a frame");
        });
    }

    #[test]
    fn cpu_inflight_is_off_unless_a_positive_number() {
        assert_eq!(cpu_inflight(None), None);
        assert_eq!(cpu_inflight(Some("2")), Some(2));
        assert_eq!(cpu_inflight(Some(" 4 ")), Some(4));
        for bad in ["0", "", "  ", "-2", "three", "2.5", "99999999999999999999999"] {
            assert_eq!(cpu_inflight(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn cpu_cap_holds_and_combines_with_the_gpu_cap() {
        // #1615: CPU renders had no cap; a GPU cap alone still lapses when the GPU stops.
        let caps = |gpu, cpu| Inflight { gpu, cpu };
        for live in [true, false] {
            assert_eq!(caps(None, None).renders(live), None);
            assert_eq!(caps(None, Some(2)).renders(live), Some(2));
        }
        assert_eq!(caps(Some(1), None).renders(true), Some(1));
        assert_eq!(caps(Some(1), None).renders(false), None);
        assert_eq!(caps(Some(3), Some(2)).renders(true), Some(2));
        assert_eq!(caps(Some(1), Some(4)).renders(true), Some(1));
        // A CPU cap of 2 on 8 threads renders at most 2 frames at once.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        let (now, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| map_frames_while((0..16).collect(), caps(None, Some(2)), || true, |k| track(&now, &max, k), |_, k| k));
        assert_eq!(out, (0..16).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) <= 2, "{max:?} frames in flight");
    }

    /// Counts `k` in flight in `now`, records the most in `max`, and holds it for a moment.
    fn track(now: &AtomicUsize, max: &AtomicUsize, k: u64) -> u64 {
        let c = now.fetch_add(1, Ordering::SeqCst) + 1;
        max.fetch_max(c, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(5));
        now.fetch_sub(1, Ordering::SeqCst);
        k
    }

    #[test]
    fn a_cpu_cap_bounds_the_frames_parallel_gops_hold() {
        use effectcraft_project::render_queue::{RateControlMode, RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;

        if overridden(&[CPU_INFLIGHT_ENV]) {
            return;
        }
        let mut p = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Quality;
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &om,
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        // As Auto settles its cap.
        let settle = |cap| *cx.cpu_frames.lock().unwrap() = Some(cap);
        let gops = || pool.install(|| crate::gop::Gops::new(&cx, 4, 16, 16, 0..16, || Ok(()))).unwrap();

        // Settled after the four lanes were made.
        let mut late = gops();
        assert!(late.parallel());
        settle(Some(2));
        let (held, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let render = |indices: Vec<u64>| {
            let count = indices.len();
            max.fetch_max(held.fetch_add(count, Ordering::SeqCst) + count, Ordering::SeqCst);
            std::future::ready(vec![Vec::<u8>::new(); count])
        };
        let encode = |_: &mut (), _: &Vec<u8>, k| {
            held.fetch_sub(1, Ordering::SeqCst);
            Ok((k, 0))
        };
        let out = pool.install(|| effectcraft_render::passes::block_on(late.batch(&cx, 0..16, render, encode, |_| Ok(())))).unwrap();
        assert_eq!(out, (0..16).collect::<Vec<_>>());
        assert!(max.load(Ordering::SeqCst) <= 2, "{max:?} frames held");

        // Known when the lanes are made: a cap of one encodes a single stream.
        settle(Some(1));
        assert!(!gops().parallel());
    }

    #[test]
    fn a_cpu_cap_bounds_the_images_waiting_to_encode() {
        // Review of #1615: a window of one image per thread was rendered before any encoded, so
        // a cap of 2 on 8 threads still held 8 finished images.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        for gpu in [None, Some(1)] {
            let (held, max) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let out = pool.install(|| {
                map_frames_while(
                    (0..20).collect(),
                    Inflight { gpu, cpu: Some(2) },
                    || true,
                    |k| {
                        let c = held.fetch_add(1, Ordering::SeqCst) + 1;
                        max.fetch_max(c, Ordering::SeqCst);
                        k
                    },
                    |k, img| {
                        held.fetch_sub(1, Ordering::SeqCst);
                        assert_eq!(k, img);
                        k
                    },
                )
            });
            assert_eq!(out, (0..20).collect::<Vec<_>>());
            assert!(max.load(Ordering::SeqCst) <= 2, "gpu {gpu:?}: {max:?} images held");
        }
    }

    #[test]
    fn the_cpu_cap_takes_over_once_the_gpu_stops() {
        // Review of #1615: with both caps, frames after the GPU stopped rendered one at a time.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
        let (live, now, max) = (AtomicBool::new(true), AtomicUsize::new(0), AtomicUsize::new(0));
        let out = pool.install(|| {
            map_frames_while(
                (0..40).collect(),
                Inflight { gpu: Some(1), cpu: Some(4) },
                || live.load(Ordering::SeqCst),
                |k| {
                    if k == 1 {
                        live.store(false, Ordering::SeqCst);
                    }
                    if k < 4 {
                        return k;
                    }
                    track(&now, &max, k)
                },
                |_, k| k,
            )
        });
        assert_eq!(out, (0..40).collect::<Vec<_>>());
        let max = max.load(Ordering::SeqCst);
        assert!((2..=4).contains(&max), "{max} frames in flight after the GPU stopped");
    }

    #[test]
    fn gpu_inflight_override_is_a_positive_number_or_ignored() {
        assert_eq!(gpu_inflight_env(None), None);
        assert_eq!(gpu_inflight_env(Some("3")), Some(3));
        assert_eq!(gpu_inflight_env(Some(" 5 ")), Some(5));
        for bad in ["0", "", "-2", "three", "2.5", "99999999999999999999999"] {
            assert_eq!(gpu_inflight_env(Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn auto_gpu_frames_follow_the_memory_budget() {
        // #3335: Auto renders as many GPU frames at once as the budget has room for, 1 to 3.
        const GIB: u64 = 1 << 30;
        let m = |budget: u64, peak: u64, frame: u64, reserve: u64| Some(FrameMemory { budget, peak, frame, reserve });
        // Unknown memory (no allocator report, no budget): one frame.
        assert_eq!(auto_gpu_frames(None), 1);
        assert_eq!(auto_gpu_frames(m(0, GIB, GIB / 2, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, 0, GIB / 2, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, 0, 0)), 1);
        // #879 on an 8 GB card: one frame peaked at 6.3 GB, over the 3 GiB budget: one.
        assert_eq!(auto_gpu_frames(m(3 * GIB, 63 * GIB / 10, 5 * GIB, 0)), 1);
        // Frames that had to wait for memory report the whole budget per frame: one.
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, 3 * GIB, 0)), 1);
        // Room for half a frame more, or room the upload cache may still take: one.
        assert_eq!(auto_gpu_frames(m(2 * GIB, 3 * GIB / 2, GIB, 0)), 1);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, GIB / 2, 3 * GIB / 2)), 2);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB, GIB / 2, 2 * GIB)), 1);
        // Room for one more frame: two; ample room: three, never more.
        assert_eq!(auto_gpu_frames(m(3 * GIB, 2 * GIB, GIB, 0)), 2);
        assert_eq!(auto_gpu_frames(m(3 * GIB, GIB / 2, GIB / 4, 0)), 3);
        assert_eq!(auto_gpu_frames(m(u64::MAX, 1, 1, 0)), 3);
    }

    #[test]
    fn gpu_frames_come_from_the_environment_the_setting_or_auto() {
        let ample = Some(Some(FrameMemory { budget: 3 << 30, peak: 1 << 29, frame: 1 << 28, reserve: 1 << 28 }));
        let n = |env, pref, measured| resolve_gpu_frames(env, pref, measured).map(|(n, _)| n);
        // Auto: unsettled until a GPU frame rendered, then measured.
        assert_eq!(n(None, None, None), None);
        assert_eq!(n(None, None, Some(None)), Some(1));
        assert_eq!(n(None, None, ample), Some(3));
        // The setting's 1, 2 or 3, without measuring.
        for k in 1..=3 {
            assert_eq!(n(None, Some(k), None), Some(k));
            assert_eq!(n(None, Some(k), ample), Some(k));
        }
        // The environment overrides both; a bad value is ignored.
        assert_eq!(n(Some("2"), Some(1), None), Some(2));
        assert_eq!(n(Some("4"), None, ample), Some(4));
        assert_eq!(n(Some("zero"), Some(1), None), Some(1));
        let (_, why) = resolve_gpu_frames(None, None, ample).unwrap();
        assert_eq!(why, "Auto: 256 MiB per frame, 512 MiB peak and 256 MiB cache reserve in a 3072 MiB budget");
    }

    /// An accelerator reporting `memory` once asked (renders nothing itself).
    struct MemAccel(effectcraft_render::FrameMemory);
    impl effectcraft_render::Accelerator for MemAccel {
        fn name(&self) -> String {
            "mem".into()
        }
        fn comp_frame(&self, _r: &Renderer, _comp: effectcraft_project::ItemId, _t: Tick) -> Option<Image> {
            None
        }
        fn supports_effect(&self, _id: &str) -> bool {
            false
        }
        fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
            None
        }
        fn frame_memory(&self) -> Option<effectcraft_render::FrameMemory> {
            Some(self.0)
        }
    }

    #[test]
    fn shared_memory_after_warmup_prices_the_uncropped_frame_and_all_pending_pairs() {
        use effectcraft_project::render_queue::RenderSettings;
        if overridden(&[GPU_INFLIGHT_ENV, CPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        struct Shared;
        impl effectcraft_render::Accelerator for Shared {
            fn name(&self) -> String {
                "shared".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, _: Tick) -> Option<Image> {
                Some(Image::filled(65, 37, [0.0; 4]))
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
            fn shared_frame_estimate(&self, canvas: (u32, u32)) -> Option<FrameMemory> {
                assert_eq!(canvas, (65, 37));
                Some(FrameMemory { budget: 2048, peak: 256, frame: 256, reserve: 128 })
            }
            fn yuv420_slots(&self, w: u32, h: u32, _: Yuv420, room: u64) -> usize {
                assert_eq!((w, h), (16, 8));
                (room / 64).min(3) as usize
            }
        }
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(65, 37, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::H264);
        output.crop.enabled = true;
        output.crop.right = 49;
        output.crop.bottom = 29;
        let free = AtomicUsize::new(4096);
        let samples = AtomicUsize::new(0);
        let read = || {
            samples.fetch_add(1, Ordering::Relaxed);
            Some(free.load(Ordering::Relaxed) as u64).filter(|&n| n != 0)
        };
        let renderer = Mutex::new(Some(Backend::Gpu));
        let job = Job {
            project: &p,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: Some(&Shared),
            comp: cid,
            settings: &RenderSettings::default(),
            output: &output,
            path: "/h/f.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { renderer: Some(&renderer), recent_free_memory: Some(&read), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let size = output.output_size(comp, job.settings);
        let window = || cx.plane_window(size, Yuv420::default());
        assert_eq!(cx.gpu_cap(), Some(1));
        assert_eq!(window(), (1, 1));
        cx.frame_on(comp, 0, crate::JobRenderer::Gpu);
        assert!(cx.gpu_cap().unwrap() > 1);
        samples.store(0, Ordering::Relaxed);
        assert!(window().1 > 1);
        assert_eq!(samples.load(Ordering::Relaxed), 1, "one pressure reading for both limits");
        // Half the free memory covers cache growth, one extra frame and two pairs.
        let pair_room = 2 * (128 + 256 + 2 * 64);
        free.store(pair_room, Ordering::Relaxed);
        assert_eq!(window(), (2, 1));
        free.store(pair_room - 1, Ordering::Relaxed);
        assert_eq!(window(), (1, 1));
        free.store(0, Ordering::Relaxed);
        assert_eq!(cx.gpu_cap(), Some(1), "lost host telemetry");
        assert_eq!(window(), (1, 1));
        free.store(4096, Ordering::Relaxed);
        assert!(window().1 > 1, "the next batch can recover");
    }

    #[test]
    fn auto_gpu_frames_settle_after_the_first_gpu_frame() {
        // #3335: one GPU frame at a time until a frame measured the memory, then Auto's count
        // for the rest of the job; the setting skips the measurement.
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        if overridden(&[GPU_INFLIGHT_ENV, RENDERER_ENV]) {
            return;
        }
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let mut p = Project::default();
        p.settings.gpu_acceleration = true;
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let accel = MemAccel(effectcraft_render::FrameMemory { budget: 3 << 30, peak: 1 << 29, frame: 1 << 28, reserve: 0 });
        for (pref, want) in [(None, 3), (Some(2), 2), (Some(1), 1)] {
            let job = Job {
                project: &p,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: Some(&accel),
                comp: cid,
                settings: &settings,
                output: &output,
                path: "/c/f_[#####].png",
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { gpu_frames: pref, ..Default::default() },
            };
            let cx = Cx::new(&job);
            if pref.is_none() {
                assert_eq!(cx.gpu_cap(), Some(1), "before any GPU frame");
            }
            let c = cx.comp().unwrap();
            cx.frame_on(c, 0, crate::JobRenderer::Gpu);
            assert_eq!(cx.gpu_cap(), Some(want), "setting {pref:?}");
        }
    }

    #[test]
    fn gop_sink_keeps_flushed_canvas_below_moving_overlay_and_declines_deep_rgb() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Solid, Value, build};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let (w, h) = (98, 54);
        let mut comp = Comp::new(w, h, rate, rate.tick_of(8));
        comp.background = [0.35, 0.2, 0.7];
        // The large bottom solid flushes the byte canvas. The smaller
        // moving layer can wait until the sink draws its pair of rows.
        for (width, height, color) in [(11, 7, [1.0, 0.2, 0.0]), (80, 44, [0.2, 0.8, 0.4])] {
            let solid = Solid { width, height, color, pixel_aspect: 1.0 };
            let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
            let mut layer = build::layer(&mut project, &comp, "Solid", LayerSource::Solid { item }, (width, height), None);
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(71.0);
            comp.layers.push(layer);
        }
        comp.layers[0].props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([5.5, 8.5, 0.0])), Keyframe::new(rate.tick_of(6), Value::Vec3([77.25, 34.0, 0.0]))];
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
            project.settings.bit_depth = depth;
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::Hevc),
                path: "out.mp4",
                expr: None,
                footage: &NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage: true, ..Default::default() },
            };
            let mut cx = Cx::new(&job);
            // Exercise both real movie schedules without the experimental
            // sink switch. Codec padding must not admit a mismatched grid.
            cx.cpu_sink = false;
            cx.hevc_rows = Default::default();
            #[cfg(not(target_arch = "wasm32"))]
            {
                use effectcraft_render::passes::block_on;

                let comp = cx.comp().unwrap();
                cx.admit_hevc_rows(comp, (w + 2, h));
                assert!(!cx.cpu_rows());
                cx.admit_hevc_rows(comp, (w, h));
                assert_eq!(cx.cpu_rows(), depth == BitDepth::Bpc8);
                if depth == BitDepth::Bpc8 {
                    for (bits, codes) in [(8, Codes420::Eight), (10, Codes420::Ten)] {
                        let mode = Yuv420::from(codes);
                        let input = Input::Yuv420(mode);
                        let size = (Channels::Rgb, w, h);
                        let indices = vec![0, 3, 6];
                        assert!(cx.use_cpu_sink(Channels::Rgb, input));
                        let serial = block_on(cx.movie_frames(comp, indices.clone(), &Held::new(), size, input));
                        let grouped = block_on(cx.gop_frames(comp, indices.clone(), size, input, false));
                        assert_eq!((serial.len(), grouped.len()), (indices.len(), indices.len()));
                        for (i, k) in indices.into_iter().enumerate() {
                            let image = cx.renderer().comp_frame_cpu(id, rate.tick_of(k as i64));
                            let expected = mode.over(&image, comp.background);
                            for picture in [serial[i].as_ref(), &grouped[i]] {
                                assert_eq!(picture.planes(bits, w, h).unwrap().as_ref(), &expected);
                            }
                        }
                    }
                }
            }
            cx.cpu_sink = true;
            let comp = cx.comp().unwrap();
            let mut full = cx.renderer();
            full.cache = None;
            let to = Yuv420::from(Codes420::Ten);
            for k in [6, 0, 3] {
                let image = full.comp_frame_cpu(id, rate.tick_of(k));
                let picture = cx.cpu_sink_sample(comp, k as u64, crate::JobRenderer::Cpu, (w, h), Input::Yuv420(to));
                if depth == BitDepth::Bpc8 {
                    let Ok(Pixels::Yuv420(_, actual)) = picture else { panic!("expected direct byte rows") };
                    assert_eq!(actual, to.over(&image, comp.background));
                } else {
                    assert!(matches!(picture, Err(Sample::Full(original)) if original == image));
                }
            }
        }
    }

    #[test]
    fn short_non_strict_cpu_movie_packs_fresh_surfaces_without_reusing_frames() {
        use crate::encode::ByteSurface;
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, LayerSource, Solid, build};
        use effectcraft_render::{NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        project.settings.bit_depth = BitDepth::Bpc8;
        let rate = FrameRate::FPS_25;
        let (w, h) = (98, 54);
        let mut comp = Comp::new(w, h, rate, rate.tick_of(3));
        comp.background = [0.12, 0.3, 0.63];
        let solid = Solid { width: 12, height: 8, color: [166.0 / 255.0, 168.0 / 255.0, 0.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (12, 8), None);
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let choice = Mutex::new(Some(Backend::Cpu));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: Some(&NoAccel),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: false, renderer: Some(&choice), ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        cx.cpu_sink = true;
        let comp = cx.comp().unwrap();
        assert!(!cx.draws_parts(comp, w, h));
        let rgba = cx.renderer().comp_frame_cpu(id, Tick::ZERO).to_rgba8_over(comp.background);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let input = Input::ByteSurface(layout);
            let Pixels::ByteSurface(_, expected) = input.of_rgba8(rgba.clone(), w, h) else { panic!("expected packed reference") };
            let Ok(Pixels::ByteSurface(_, bytes)) = cx.cpu_sink_sample(comp, 0, crate::JobRenderer::Cpu, (w, h), input) else {
                panic!("fresh byte draw declined");
            };
            assert_eq!(bytes, expected);
            let pictures = block_on(cx.movie_frames(comp, vec![0, 1, 2], &Held::new(), (Channels::Rgb, w, h), input));
            assert_eq!(pictures.len(), 3);
            assert!(!Arc::ptr_eq(&pictures[0], &pictures[1]));
            for picture in pictures {
                assert!(matches!(picture.as_ref(), Pixels::ByteSurface(mode, data) if *mode == layout && data == &expected));
            }
        }
    }

    #[test]
    fn hidden_motion_shares_one_picture_until_a_middle_sample_escapes() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Solid, Value, build};
        use effectcraft_render::{NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(64, 32, rate, Tick::from_seconds_f64(1.0));
        for (width, height, color) in [(32, 16, [0.0, 1.0, 0.0]), (8, 8, [1.0, 0.0, 0.0])] {
            let solid = Solid { width, height, color, pixel_aspect: 1.0 };
            let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
            let layer = build::layer(&mut project, &comp, "Solid", LayerSource::Solid { item }, (width, height), None);
            comp.layers.push(layer);
        }
        // The card covers x = [16, 48). Only frame 5 shows any red.
        comp.layers[1].props.prop_mut("transform/position").unwrap().keys = [20.0, 24.0, 28.0, 32.0, 36.0, 19.0, 36.0]
            .into_iter()
            .enumerate()
            .map(|(k, x)| Keyframe::new(rate.tick_of(k as i64), Value::Vec3([x, 16.0, 0.0])))
            .collect();
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::H264),
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let held = Held { certify: true, ..Held::new() };
        let to = Yuv420::default();
        let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, (Channels::Rgb, comp.width, comp.height), Input::Yuv420(to)));
        let mut pictures = batch(vec![0, 1]);
        pictures.extend(batch(vec![2, 3]));
        assert!(pictures.iter().all(|p| Arc::ptr_eq(p, &pictures[0])));
        pictures.extend(batch(vec![4, 5, 6]));
        assert_eq!(pictures.len(), 7);
        let mut full = cx.renderer();
        full.cache = None;
        for (k, picture) in pictures.iter().enumerate() {
            let img = full.comp_frame(id, rate.tick_of(k as i64));
            let rgba = img.to_rgba8_over(comp.background);
            let expected = to.convert(&rgba, comp.width as usize, comp.height as usize);
            let Pixels::Yuv420(_, actual) = picture.as_ref() else { panic!("missing movie planes") };
            assert_eq!(actual, &expected, "frame {k}");
        }

        use crate::encode::ByteSurface::{Nv12, P010Le};

        // The same certificate may span submission windows, but only for
        // the exact layout. Changing the input must invalidate that tail.
        let held = Held { certify: true, ..Held::new() };
        let batch = |ks, layout| block_on(cx.movie_frames(comp, ks, &held, (Channels::Rgb, comp.width, comp.height), Input::ByteSurface(layout)));
        let first = batch(vec![0, 1], Nv12);
        let second = batch(vec![2, 3], Nv12);
        assert!(Arc::ptr_eq(&first[0], &second[1]));
        let mut next = batch(vec![4], P010Le);
        next.extend(batch(vec![5, 6], P010Le));
        assert_eq!(next.len(), 3);
        for (i, picture) in next.iter().enumerate() {
            let img = full.comp_frame(id, rate.tick_of(4 + i as i64));
            let expected = Input::ByteSurface(P010Le).of_rgba8(img.to_rgba8_over(comp.background), comp.width, comp.height);
            let Pixels::ByteSurface(P010Le, actual) = picture.as_ref() else { panic!("wrong surface") };
            let Pixels::ByteSurface(_, expected) = expected else { panic!("missing reference") };
            assert_eq!(*actual, expected);
        }
    }

    #[test]
    fn ordinary_movie_holds_require_the_same_job_and_packing() {
        use crate::encode::ByteSurface::{Nv12, P010Le};
        use effectcraft_color::Label;
        use effectcraft_project::ItemKind;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_render::{NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc8;
        let mut comp = Comp::new(64, 32, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        comp.background = [0.16, 0.75, 0.25];
        let id = project.add_item("Hold", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "hold.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let held = Held { certify: false, ..Held::new() };
        let draw = |cx: &Cx, k, mode| {
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            block_on(cx.movie_frames(comp, vec![k], &held, size, Input::ByteSurface(mode))).pop().unwrap()
        };
        let cx = Cx::new(&job);
        let first = draw(&cx, 0, Nv12);
        assert!(Arc::ptr_eq(&first, &draw(&cx, 1, Nv12)));
        let ten = draw(&cx, 2, P010Le);
        let Pixels::ByteSurface(P010Le, bytes) = ten.as_ref() else { panic!("held NV12 crossed a P010 transition") };
        let comp = cx.comp().unwrap();
        let rgba = cx.frame(comp, 2).to_rgba8_over(comp.background);
        let Pixels::ByteSurface(_, reference) = Input::ByteSurface(P010Le).of_rgba8(rgba, comp.width, comp.height) else { panic!() };
        assert_eq!(bytes, &reference);
        let next = draw(&Cx::new(&job), 3, P010Le);
        assert!(!Arc::ptr_eq(&ten, &next));
    }

    #[test]
    fn queued_affine_hold_keeps_the_first_draws_record_across_windows() {
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_render::{LayerCache, NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        let (mut project, id) = crate::cert::visibility_tests::panels(176.0, true);
        project.settings.gpu_acceleration = true;
        let layers = LayerCache::new(1 << 20);
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let choice = Mutex::new(Some(Backend::Cpu));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::H264),
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: Some(&NoAccel),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions {
                strict_footage: true,
                renderer: Some(&choice),
                caches: Some(crate::JobCaches { cpu: &layers, gpu: &layers }),
                kept: Some(disk.as_ref()),
                ..Default::default()
            },
        };
        let mut cx = Cx::new(&job);
        cx.exact_holds = false;
        cx.sparse_tiles = false;
        let comp = cx.comp().unwrap();
        let held = Held { certify: true, ..Held::new() };
        let size = (Channels::Rgb, comp.width, comp.height);
        let to = Yuv420::default();
        let batch = |ks| block_on(cx.movie_frames(comp, ks, &held, size, Input::Yuv420(to)));
        let mut pictures = batch(vec![27, 28]);
        let kept = cx.kept.get().unwrap();
        // The writer may have consumed the preceding window's records.
        let since = kept.files(27).unwrap().since();
        kept.forget(27);
        kept.forget(28);
        pictures.extend(batch(vec![29, 30]));
        assert!(pictures.iter().all(|p| Arc::ptr_eq(p, &pictures[0])));
        assert_eq!(kept.files(29).unwrap().since(), since);
        assert_eq!(kept.files(30).unwrap().since(), since);
        pictures.extend(batch(vec![31, 32]));
        let mut full = cx.renderer();
        full.cache = None;
        assert_eq!(pictures.len(), 6);
        for (k, picture) in (27..=32).zip(pictures) {
            let img = full.comp_frame_cpu(id, FrameRate::FPS_25.tick_of(k));
            let expected = to.convert(&img.to_rgba8_over(comp.background), comp.width as usize, comp.height as usize);
            assert_eq!(*picture.planes(8, comp.width, comp.height).unwrap(), expected, "frame {k}");
        }
        *choice.lock().unwrap() = Some(Backend::Gpu);
        assert!(!crate::cert::Certifier::holds_batch(&Cx::new(&job), 27, &[28, 29]));
    }

    #[test]
    fn exact_movie_and_sparse_gop_share_returning_poses_without_losing_the_pulse() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Value, build};
        use effectcraft_render::{NoFootage, passes::block_on};
        use effectcraft_time::FrameRate;

        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(32, 16, rate, Tick::from_seconds_f64(1.0));
        let mut shape = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (32, 16), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let rect = build::shape_rect(ids, [13.0, 7.0], [0.0; 2], 0.0);
        let fill = build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]);
        let contents = shape.props.sub_mut("contents").unwrap();
        contents.children.push(rect.into());
        contents.children.push(fill.into());
        shape.props.prop_mut("transform/opacity").unwrap().keys =
            [(3, 100.0), (4, 0.0), (5, 100.0)].into_iter().map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v))).collect();
        comp.layers.push(shape);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::H264),
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        cx.exact_holds = true;
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let held = Held::new();
        let to = Yuv420::default();
        let movie = |ks, mode| block_on(cx.movie_frames(comp, ks, &held, size, Input::Yuv420(mode)));
        let first = movie(vec![2], to);
        let window = movie(vec![3, 4, 5], to);
        assert!(Arc::ptr_eq(&first[0], &window[0]) && Arc::ptr_eq(&window[0], &window[2]));
        assert!(!Arc::ptr_eq(&window[0], &window[1]));
        let indices = [8, 4, 0];
        let gop = block_on(cx.gop_frames(comp, indices.to_vec(), size, Input::Yuv420(to), false));
        let [Pixels::Held420(a), Pixels::Held420(b), Pixels::Held420(c)] = gop.as_slice() else { panic!("missing GOP pictures") };
        assert!(Arc::ptr_eq(a, c));
        assert_ne!(a, b);
        let continuation = block_on(cx.gop_frames(comp, vec![9], size, Input::Yuv420(to), false));
        let [Pixels::Held420(continued)] = continuation.as_slice() else { panic!("missing held picture") };
        assert!(Arc::ptr_eq(a, continued));
        let across_pulse = block_on(cx.gop_frames(comp, vec![4, 10], size, Input::Yuv420(to), false));
        let [Pixels::Held420(pulse), Pixels::Held420(after)] = across_pulse.as_slice() else { panic!("missing pulse") };
        assert_eq!(pulse, b);
        assert!(Arc::ptr_eq(a, after));
        let mut full = cx.renderer();
        full.cache = None;
        for (k, px) in (3..=5).zip(window.iter().map(Arc::as_ref)).chain(indices.into_iter().zip(&gop)) {
            let img = full.comp_frame(id, rate.tick_of(k as i64));
            let expected = to.convert(&img.to_rgba8_over(comp.background), comp.width as usize, comp.height as usize);
            assert_eq!(*px.planes(8, comp.width, comp.height).unwrap(), expected, "frame {k}");
        }
        let mean = Yuv420::from(Codes420::EightMean);
        let next_pass = block_on(cx.gop_frames(comp, vec![11], size, Input::Yuv420(mean), false));
        let [Pixels::Held420(changed)] = next_pass.as_slice() else { panic!("missing repacked picture") };
        assert!(!Arc::ptr_eq(a, changed));
        let repacked = movie(vec![6], mean);
        assert!(matches!(repacked[0].as_ref(), Pixels::Yuv420(mode, _) if *mode == mean));
        let mut other = Cx::new(&job);
        other.exact_holds = true;
        let next = block_on(other.movie_frames(other.comp().unwrap(), vec![7], &held, size, Input::Yuv420(mean)));
        assert!(!Arc::ptr_eq(&repacked[0], &next[0]));

        // The ordinary generated-art path also sees A B A in one scheduler
        // pass, and a kept export must record all three dependencies.
        let dir = tempfile::tempdir().unwrap();
        let cache = effectcraft_render::disk_cache::DiskCache::open(dir.path(), 1 << 20).unwrap();
        let kept_job = Job {
            output: &OutputModule::for_format(OutputFormat::Hevc),
            options: crate::JobOptions { strict_footage: true, kept: Some(cache.as_ref()), ..Default::default() },
            ..job
        };
        let mut kept_cx = Cx::new(&kept_job);
        kept_cx.exact_holds = false;
        kept_cx.sparse_tiles = false;
        assert!(kept_cx.gop_hold_source(comp));
        kept_cx.gop_holds.set(true).unwrap();
        let batch = block_on(kept_cx.gop_frames(comp, indices.to_vec(), size, Input::Yuv420(to), false));
        let [Pixels::Held420(left), Pixels::Held420(middle), Pixels::Held420(right)] = batch.as_slice() else { panic!("missing kept poses") };
        assert!(Arc::ptr_eq(left, right));
        assert_eq!((left, middle, right), (a, b, c));
        let reads = kept_cx.kept.get().unwrap();
        assert_eq!(reads.files(0).unwrap().since(), reads.files(8).unwrap().since());
        assert!(reads.files(4).is_some());
    }

    /// A job that settled on the GPU draws a pose once per pass, both where the GPU packs the planes
    /// and where a disk cache keeps the conversion on the CPU.
    #[test]
    fn a_gpu_job_draws_a_returning_pose_once_per_pass() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Value, build};
        use effectcraft_raster::yuv::Planes;
        use effectcraft_render::{Accelerator, NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        /// Shows a white frame 4 and black ones around it.
        #[derive(Default)]
        struct Device {
            drawn: AtomicUsize,
        }

        impl Accelerator for Device {
            fn name(&self) -> String {
                "poses".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick) -> Option<Image> {
                self.drawn.fetch_add(1, Ordering::Relaxed);
                Some(Image::filled(16, 8, if t == FrameRate::FPS_25.tick_of(4) { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] }))
            }
            fn comp_frame_yuv420(&self, _: &Renderer, _: effectcraft_project::ItemId, t: Tick, _: [f32; 3], _: Yuv420) -> Option<Pending420<'_>> {
                self.drawn.fetch_add(1, Ordering::Relaxed);
                let luma = if t == FrameRate::FPS_25.tick_of(4) { 235 } else { 16 };
                Some(Pending420::new(move || Some(Frame420::Bits8(Planes { y: vec![luma; 128], u: vec![128; 32], v: vec![128; 32] }))))
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        let mut comp = Comp::new(16, 8, rate, Tick::from_seconds_f64(1.0));
        let mut shape = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (16, 8), None);
        shape.props.prop_mut("transform/opacity").unwrap().keys =
            [(3, 100.0), (4, 0.0), (5, 100.0)].into_iter().map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v))).collect();
        comp.layers.push(shape);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        for kept in [None, Some(disk.as_ref())] {
            let device = Device::default();
            let gpu = Mutex::new(Some(Backend::Gpu));
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::Hevc),
                path: "out.mp4",
                expr: None,
                footage: &NoFootage,
                accel: Some(&device),
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { renderer: Some(&gpu), kept, strict_footage: true, ..Default::default() },
            };
            let mut cx = Cx::new(&job);
            let input = Input::Yuv420(Yuv420::default());
            let ks = [8, 4, 12, 16];
            let pass = |cx: &mut Cx<'_>| {
                device.drawn.store(0, Ordering::Relaxed);
                let pictures = block_on(cx.gop_frames(cx.comp().unwrap(), ks.to_vec(), (Channels::Rgb, 16, 8), input, true));
                (pictures, device.drawn.load(Ordering::Relaxed))
            };
            // (the reusing pass first: the other one leaves a record for every frame)
            let (reused, once) = pass(&mut cx);
            if let Some(kept) = cx.kept.get() {
                assert!(ks.iter().all(|&k| kept.files(k).is_some()), "a frame has no record of its files");
            }
            cx.keyed_holds = false;
            let (every, all) = pass(&mut cx);
            assert_eq!((every.len(), reused.len()), (ks.len(), ks.len()));
            assert!(once < all, "drew {once} of {all}");
            for (a, b) in every.iter().zip(&reused) {
                assert_eq!(a.planes(8, 16, 8).unwrap(), b.planes(8, 16, 8).unwrap());
            }
            assert_ne!(reused[0].planes(8, 16, 8).unwrap(), reused[1].planes(8, 16, 8).unwrap(), "the pulse");
        }
    }

    #[test]
    fn av1_open_can_prove_a_short_logged_nested_card_before_the_gpu_choice() {
        use crate::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo};
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, LayerSource, build};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;

        struct Probe(Mutex<Option<bool>>);
        impl HardwareVideo for Probe {
            fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
                panic!("expected the picture hint")
            }

            fn open_with_hold_hint<'a>(
                &'a self,
                r: &HardwareRequest,
                _: Option<&'a AtomicBool>,
                one: &dyn Fn(std::time::Duration) -> bool,
            ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
                assert!(r.frames < PROBE_MIN_JOB && r.bit_depth == 8);
                *self.0.lock().unwrap() = Some(one(std::time::Duration::MAX));
                Err(HardwareRefusal::Declined("preflight only".into()))
            }
        }

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        project.settings.bit_depth = BitDepth::Bpc16;
        let rate = FrameRate::FPS_25;
        let mut child = Comp::new(128, 80, rate, rate.tick_of(11));
        let mut shape = build::layer(&mut project, &child, "Card", LayerSource::Shape, (128, 80), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = shape.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [32.0, 24.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [0.4, 0.25, 0.0, 1.0]).into());
        child.layers.push(shape);
        let item = project.add_item("Card", Label::Red, None, ItemKind::Comp(child.into()));
        let mut parent = Comp::new(128, 80, rate, rate.tick_of(11));
        let nested = build::layer(&mut project, &parent, "Nested", LayerSource::Comp { item }, (128, 80), None);
        parent.layers.push(nested);
        let id = project.add_item("Parent", Label::Red, None, ItemKind::Comp(parent.into()));
        for strict_footage in [true, false] {
            let probe = Probe(Mutex::new(None));
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::Av1),
                path: "card.mp4",
                expr: None,
                footage: &NoFootage,
                accel: Some(&NoAccel),
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage, hardware: Some(&probe), log: RenderLog::PlusPerFrameInfo, ..Default::default() },
            };
            let mut cx = Cx::new(&job);
            *cx.choice.get_mut().unwrap() = None;
            let codes = crate::encode::output_codes(&project.settings, Channels::Rgb);
            assert!(crate::hardware::open(&cx, 128, 80, rate, codes).unwrap().is_none());
            assert_eq!(*probe.0.lock().unwrap(), Some(strict_footage));
            assert!(cx.choice().is_none());
            assert!(cx.frame_times.as_ref().unwrap().lock().unwrap().is_empty());
            cx.settle_constant_movie(cx.comp().unwrap(), &[0, 1], std::time::Duration::MAX);
            assert!(cx.choice().is_none(), "per-frame logs need all the draws");
            cx.frame_times = None;
            let comp = cx.comp().unwrap();
            cx.settle_constant_movie(comp, &[0, 1], std::time::Duration::ZERO);
            assert!(cx.choice().is_none());
            cx.settle_constant_movie(comp, &[0, 1], std::time::Duration::MAX);
            if strict_footage {
                assert_eq!(cx.choice().unwrap().renderer, crate::JobRenderer::Cpu);
                assert_eq!(cx.runs(comp, &[0, 1, 2, 3]).len(), 1);
            } else {
                assert!(cx.choice().is_none());
            }
        }
    }

    /// The app attaches a GPU, layer caches and a disk cache to every export. A job that settled on
    /// the CPU still reuses equal pictures, and each frame has a record of what it was drawn from.
    #[test]
    fn exact_holds_reach_a_queue_job_with_a_gpu_and_a_disk_cache_attached() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Value, build};
        use effectcraft_render::{LayerCache, NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        let mut comp = Comp::new(32, 16, rate, Tick::from_seconds_f64(1.0));
        let mut shape = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (32, 16), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let rect = build::shape_rect(ids, [13.0, 7.0], [0.0; 2], 0.0);
        let fill = build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]);
        let contents = shape.props.sub_mut("contents").unwrap();
        contents.children.push(rect.into());
        contents.children.push(fill.into());
        shape.props.prop_mut("transform/opacity").unwrap().keys =
            [(3, 100.0), (4, 0.0), (5, 100.0)].into_iter().map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v))).collect();
        comp.layers.push(shape);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let layers = LayerCache::new(1 << 20);
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let options = || crate::JobOptions {
            strict_footage: true,
            caches: Some(crate::JobCaches { cpu: &layers, gpu: &layers }),
            kept: Some(disk.as_ref()),
            ..Default::default()
        };
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::H264),
            path: "out.mp4",
            expr: None,
            footage: &NoFootage,
            accel: Some(&NoAccel),
            nested_switches: true,
            sink: None,
            options: options(),
        };
        let settled = |renderer| {
            let mut cx = Cx::new(&job);
            cx.exact_holds = true;
            *cx.choice.get_mut().unwrap() = None;
            cx.decide(Choice { renderer, gpu_ms: None, cpu_ms: None, why: "test" });
            cx
        };
        let cx = settled(crate::JobRenderer::Cpu);
        // The first and last keys agree across this pulse. Preflight must
        // also inspect the intervening frames before offering a movie hold.
        assert!(cx.one_movie_picture(4, std::time::Duration::MAX));
        assert!(!cx.one_movie_picture(7, std::time::Duration::MAX));
        assert!(!cx.one_movie_picture(4, std::time::Duration::ZERO));
        // External AV1 opens before the automatic selection probe. Checking
        // a static prefix must neither choose a compositor nor hide a pulse.
        let mut auto = Cx::new(&job);
        *auto.choice.get_mut().unwrap() = None;
        auto.frame_times = Some(Mutex::default());
        assert!(auto.one_av1_picture(4, std::time::Duration::MAX));
        assert!(!auto.one_av1_picture(7, std::time::Duration::MAX));
        assert!(!auto.one_av1_picture(4, std::time::Duration::ZERO));
        assert!(auto.choice().is_none());
        assert!(auto.frame_times.as_ref().unwrap().lock().unwrap().is_empty());
        auto.frame_times = None;
        auto.settle_constant_movie(auto.comp().unwrap(), &[0, 1], std::time::Duration::MAX);
        assert!(auto.choice().is_none(), "the pulse outside the first batch rules out a constant movie");
        let gpu = settled(crate::JobRenderer::Gpu);
        assert!(gpu.one_av1_picture(4, std::time::Duration::MAX));
        assert!(!gpu.one_av1_picture(7, std::time::Duration::MAX));
        // Equal endpoints must never absorb the middle pulse. At frame
        // five the new run is only one picture long.
        assert_eq!(cx.movie_tail(4, std::time::Duration::MAX), 4);
        assert_eq!(cx.movie_tail(6, std::time::Duration::MAX), 0);
        assert_eq!(cx.movie_tail(7, std::time::Duration::MAX), 2);
        assert_eq!(cx.movie_tail(7, std::time::Duration::ZERO), 0);
        assert_eq!(settled(crate::JobRenderer::Gpu).movie_tail(7, std::time::Duration::MAX), 0);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let to = Yuv420::default();
        let held = Held::new();
        let mut movie = block_on(cx.movie_frames(comp, vec![2, 3, 4], &held, size, Input::Yuv420(to)));
        movie.extend(block_on(cx.movie_frames(comp, vec![5, 6], &held, size, Input::Yuv420(to))));
        assert!(Arc::ptr_eq(&movie[0], &movie[1]) && Arc::ptr_eq(&movie[3], &movie[4]));
        assert_ne!(movie[0].planes(8, comp.width, comp.height).unwrap(), movie[2].planes(8, comp.width, comp.height).unwrap(), "the pulse");
        let mut gop = block_on(cx.gop_frames(comp, vec![16, 4, 8], size, Input::Yuv420(to), false));
        gop.extend(block_on(cx.gop_frames(comp, vec![12], size, Input::Yuv420(to), false)));
        let [Pixels::Held420(a), Pixels::Held420(pulse), Pixels::Held420(b), Pixels::Held420(later)] = gop.as_slice() else { panic!("missing GOP pictures") };
        assert!(Arc::ptr_eq(a, b) && Arc::ptr_eq(a, later));
        assert_ne!(a, pulse);

        let mut full = cx.renderer();
        full.cache = None;
        let kept = cx.kept.get().unwrap();
        for (k, px) in (2..=6).zip(movie.iter().map(Arc::as_ref)).chain([16, 4, 8, 12].into_iter().zip(&gop)) {
            let img = full.comp_frame(id, rate.tick_of(k as i64));
            let expected = to.convert(&img.to_rgba8_over(comp.background), comp.width as usize, comp.height as usize);
            assert_eq!(*px.planes(8, comp.width, comp.height).unwrap(), expected, "frame {k}");
            assert!(kept.files(k).is_some(), "frame {k} has no record of its files");
        }
        let gpu = settled(crate::JobRenderer::Gpu);
        assert!(crate::cert::ExactBatch::for_pass(&gpu, None, &[2, 3]).is_none(), "a GPU picture is not a CPU one");
        assert!(crate::cert::ExactBatch::for_splice(&cx, &[2, 3]).is_none(), "replayed packets have no records");
    }

    #[test]
    fn resized_exact_poses_share_only_the_delivered_planes_and_carry_their_reads() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::{RenderSettings, Resize};
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Solid, Value, build};
        use effectcraft_render::{NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(25));
        let solid = Solid { width: 12, height: 8, color: [1.0, 0.1, 0.0], pixel_aspect: 1.0 };
        let item = project.add_item("Red", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Red", LayerSource::Solid { item }, (12, 8), None);
        layer.props.prop_mut("transform/opacity").unwrap().keys =
            [(3, 100.0), (4, 0.0), (5, 100.0)].into_iter().map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v))).collect();
        comp.layers.push(layer);
        let id = project.add_item("Card", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 20).unwrap();
        for (width, height, quality) in [(18, 10, ResizeQuality::Low), (45, 23, ResizeQuality::High)] {
            let mut output = OutputModule::for_format(OutputFormat::H264);
            output.resize = Resize { enabled: true, width, height, quality, lock_aspect: false };
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &output,
                path: "resized.mp4",
                expr: None,
                footage: &NoFootage,
                accel: Some(&NoAccel),
                nested_switches: true,
                sink: None,
                options: crate::JobOptions { strict_footage: true, kept: Some(cache.as_ref()), ..Default::default() },
            };
            let mut cx = Cx::new(&job);
            cx.exact_holds = true;
            cx.cpu_sink = quality == ResizeQuality::Low;
            cx.sparse_tiles = false;
            *cx.choice.get_mut().unwrap() = None;
            assert!(crate::cert::ExactBatch::for_pass(&cx, None, &[2, 3]).is_none());
            cx.decide(Choice { renderer: crate::JobRenderer::Gpu, gpu_ms: None, cpu_ms: None, why: "test" });
            assert!(crate::cert::ExactBatch::for_pass(&cx, None, &[2, 3]).is_none());
            *cx.choice.get_mut().unwrap() = None;
            cx.decide(Choice { renderer: crate::JobRenderer::Cpu, gpu_ms: None, cpu_ms: None, why: "test" });
            cx.frame_times = Some(Mutex::default());
            assert!(crate::cert::ExactBatch::for_pass(&cx, None, &[2, 3]).is_none());
            cx.frame_times = None;
            let comp = cx.comp().unwrap();
            let (w, h) = output.output_size(comp, job.settings);
            let size = (Channels::Rgb, w, h);
            let input = Input::Yuv420(Yuv420::default());
            assert!(cx.exact_input(comp, (Channels::Rgb, h, w), input).is_none());
            let kept = cx.kept.get().unwrap();
            let held = Held::new();
            let serial = |ks| block_on(cx.movie_frames(comp, ks, &held, size, input));
            let first = serial(vec![2]);
            let since = kept.files(2).unwrap().since();
            kept.forget(2);
            let window = serial(vec![3, 4, 5]);
            assert!(Arc::ptr_eq(&first[0], &window[0]) && Arc::ptr_eq(&window[0], &window[2]));
            assert_ne!(window[0].planes(8, w, h).unwrap(), window[1].planes(8, w, h).unwrap());
            assert_eq!(kept.files(3).unwrap().since(), since);
            held.last.lock().unwrap().as_mut().unwrap().files.as_mut().unwrap().mark_unkeyed();
            let next = serial(vec![6]);
            assert!(!Arc::ptr_eq(&next[0], &window[2]));
            assert!(kept.self_contained(6));
            let pass = |ks| block_on(cx.gop_frames(comp, ks, size, input, false));
            let sparse = pass(vec![16, 4, 8]);
            kept.forget(8);
            let later = pass(vec![12]);
            let [Pixels::Held420(a), Pixels::Held420(pulse), Pixels::Held420(b)] = sparse.as_slice() else { panic!("unshared sparse poses") };
            let [Pixels::Held420(c)] = later.as_slice() else { panic!("missing cross-pass picture") };
            assert!(Arc::ptr_eq(a, b) && Arc::ptr_eq(b, c));
            assert_ne!(a, pulse);
            assert!(kept.self_contained(12));
            let mut full = cx.renderer();
            full.cache = None;
            for (k, px) in (3..=5).zip(window.iter().map(Arc::as_ref)).chain([16, 4, 8].into_iter().zip(&sparse)) {
                let image = cx.crop_resize(full.comp_frame_cpu(id, rate.tick_of(k)));
                let expected = input.pack(&cx, comp, &image, Channels::Rgb, w, h);
                assert_eq!(px.planes(8, w, h).unwrap(), expected.planes(8, w, h).unwrap());
            }
            kept.forget(12);
            cx.retained_gop_picture.lock().unwrap().as_mut().unwrap().files = None;
            let redrawn = pass(vec![13]);
            assert!(!matches!(redrawn.as_slice(), [Pixels::Held420(p)] if Arc::ptr_eq(p, c)));
            assert!(kept.self_contained(13));
        }
    }

    #[test]
    fn resident_preview_supplies_float_and_packed_draws_until_eviction() {
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::RenderSettings;
        use effectcraft_project::{ItemKind, LayerSource, Solid, build};
        use effectcraft_render::{NoFootage, disk_cache::DiskCache, passes::block_on};
        use effectcraft_time::FrameRate;

        struct Attached(AtomicUsize);
        impl effectcraft_render::Accelerator for Attached {
            fn name(&self) -> String {
                "attached".into()
            }
            fn comp_frame(&self, _: &Renderer, _: effectcraft_project::ItemId, _: Tick) -> Option<Image> {
                panic!("software export requested a GPU frame")
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
            fn frame_end(&self) {
                panic!("software export requested GPU cleanup")
            }
            fn cpu_frame_end(&self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let attached = Attached(AtomicUsize::new(0));
        let mut project = Project::default();
        project.settings.gpu_acceleration = false;
        let mut comp = Comp::new(33, 19, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [0.1, 0.7, 0.3], width: 13, height: 9, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let layer = build::layer(&mut project, &comp, "Solid", LayerSource::Solid { item }, (13, 9), None);
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::PngSequence),
            path: "preview_[#####].png",
            expr: None,
            footage: &NoFootage,
            accel: Some(&attached),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, kept: Some(&disk), ..Default::default() },
        };
        let previews = PreviewCache::default();
        let reads = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts { backend: Backend::Auto, guides: true, ..Default::default() });
        r.reads = Some(&reads);
        r.accel = job.accel;
        let live = previews.render(&r, id, Tick::ZERO, |img| Arc::new(img.packed(Pack::Premultiplied)), Vec::as_slice).unwrap();
        let mut cx = Cx::new(&job);
        cx.previews = Some(&previews);
        let comp = cx.comp().unwrap();
        let expected = r.comp_frame(id, Tick::ZERO);
        let stats = || cx.caches.of(crate::JobRenderer::Cpu).stats();
        let before = stats();
        assert_eq!(cx.frame(comp, 0).data, expected.data);
        let ends = attached.0.load(Ordering::Relaxed);
        assert!(ends > 0, "float preview must age the pool");
        let held = Held::<Vec<u8>>::new();
        let size = (Channels::Rgba, comp.width, comp.height);
        let packed = block_on(cx.shared(comp, vec![0], &held, size, (), async |_| Vec::new()));
        assert_eq!(packed[0].as_ref(), &expected.packed(cx.pack(comp, Channels::Rgba)));
        assert!(attached.0.load(Ordering::Relaxed) > ends, "packed preview must age the pool");
        assert_eq!(stats(), before, "neither path drew a layer");
        let files = cx.kept.get().unwrap().files(0).unwrap();
        assert!(files.is_empty() && files.is_complete() && files.since().is_some());
        let hits = cx.preview_lookups.load(Ordering::Relaxed);
        assert!(hits >= 2);
        assert!(cx.timing(1.0, 1).encoder.contains("exact CPU preview"));
        drop(live);
        assert_eq!(cx.frame(comp, 0).data, expected.data);
        assert_eq!(cx.preview_lookups.load(Ordering::Relaxed), hits);
        assert!(stats().misses > before.misses, "a cold frame renders normally");
    }

    #[test]
    fn layers_render_once_per_job() {
        // #413: a job rendered every layer of every frame from scratch (no layer cache).
        use effectcraft_color::Label;
        use effectcraft_keyframe::{Keyframe, Value};
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{ItemKind, LayerSource, Solid, build};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;
        // A solid animated only in Transform: its pixels render once, then move.
        let mut p = Project::default();
        let mut comp = Comp::new(64, 48, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 16, height: 16, pixel_aspect: 1.0 }));
        let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (16, 16), None);
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([8.0, 24.0, 0.0])), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([56.0, 24.0, 0.0]))];
        comp.layers.push(l);
        let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::PngSequence));
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/f_[#####].png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        cx.frame(comp, 0);
        let renders = cx.caches.of(cx.backend()).stats().misses;
        assert!(renders > 0);
        for i in 1..10 {
            let img = cx.frame(comp, i);
            // The frames are the ones rendered without a cache.
            let t = settings.frame_time(comp, i);
            let mut uncached = cx.renderer();
            uncached.cache = None;
            assert_eq!(img.data, uncached.comp_frame(cid, t).data, "frame {i}");
        }
        let stats = cx.caches.of(cx.backend()).stats();
        assert_eq!(stats.misses, renders, "the solid rendered on the first frame only");
        assert!(stats.hits >= 9, "{stats:?}");
    }

    #[test]
    fn overlapping_movies_share_one_worker_budget() {
        assert!(movie_threads(0).is_none());
        assert!(movie_threads(1).is_none());
        for cores in [2, 3, 4, 17, usize::MAX] {
            let (render, encode) = movie_threads(cores).unwrap();
            assert!(render > 0 && encode > 0);
            assert_eq!(render + encode, cores);
        }
    }

    #[test]
    fn worker_budget_ignores_the_pool_the_first_export_runs_in() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let narrow = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let beside = narrow.install(Beside::new);
        let expected = movie_threads(cores.min(global_pool_threads())).map(|(_, encode)| encode);
        assert_eq!(beside.encoder_threads(), expected);
    }

    /// #4982: an export render thread has an 8 MiB stack. The frame below recurses through 768
    /// levels of 4 KiB each (about 3 MiB), more than rayon's 2 MiB default, so a pool built with
    /// that default would overflow and abort the process. Only a reference to each level's array
    /// goes through `black_box`, so a debug build does not copy it in and out.
    #[test]
    fn render_pool_threads_have_room_for_a_deep_frame() {
        fn recurse(depth: usize) -> u64 {
            let frame = [depth as u8; 4096];
            let frame = std::hint::black_box(&frame);
            if depth == 0 {
                return 0;
            }
            recurse(depth - 1) + u64::from(frame[0])
        }
        let pool = render_pool_builder(1).build().expect("a render pool");
        let sum = pool.install(|| recurse(std::hint::black_box(768)));
        assert!(sum > 0, "the deep frame finished");
    }

    #[test]
    fn frames_render_beside_the_encoder() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::FrameRate;
        let mut p = Project::default();
        let comp = Comp::new(32, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        let (settings, output) = (RenderSettings::default(), OutputModule::for_format(OutputFormat::H264));
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/c/out.mp4",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        use effectcraft_render::passes::block_on;
        let want = block_on(cx.frames(comp, (0..6).collect(), |k, img| (k, img.width, img.height)));
        // On threads of their own, and taking turns (no threads): the same frames, in order.
        for beside in [Beside::shared(), &Beside(None)] {
            let (a, frames) = block_on(cx.frames_beside(beside, comp, (0..6).collect(), |k, img| (k, img.width, img.height), || 7)).unwrap();
            assert_eq!((a, &frames), (7, &want));
        }
        // A panicking encoder fails the export instead of taking the render thread down.
        let r = block_on(cx.frames_beside(Beside::shared(), comp, vec![0], |k, _| k, || -> u32 { panic!("encoder bug") }));
        match r {
            Err(crate::ExportError::Encode(e)) => assert!(e.contains("encoder bug"), "{e}"),
            other => panic!("{:?}", other.map(|(a, f)| (a, f.len()))),
        }
    }

    /// Apply output-module geometry to a synthetic frame without rendering or writing files.
    fn run_crop_resize(img: Image, output: &effectcraft_project::render_queue::OutputModule, scale: f64) -> Image {
        use effectcraft_project::render_queue::RenderSettings;
        let project = Project::default();
        let settings = RenderSettings { resolution: scale, ..Default::default() };
        let job = Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: effectcraft_project::ItemId(0),
            settings: &settings,
            output,
            path: "unused.png",
            sink: None,
            nested_switches: true,
            options: Default::default(),
        };
        Cx::new(&job).crop_resize(img)
    }

    #[test]
    fn high_quality_resize_matches_individual_samples_bit_for_bit() {
        // Include an odd border, hard coverage edges, negative and HDR colour,
        // and reductions on either side of the two-axis prefilter threshold.
        for (sw, sh, w, h) in [(1, 1, 3, 5), (9, 7, 17, 11), (16, 12, 8, 6), (17, 12, 8, 6), (17, 13, 8, 6)] {
            let mut src = Image::new(sw, sh);
            for (i, p) in src.data.iter_mut().enumerate() {
                *p = [i as f32 / 23.0 - 0.4, (i % 7) as f32 / 3.0, 0.123, if i % 5 < 2 { 0.0 } else { 1.0 }];
            }
            let actual = bicubic(&src, w, h);
            let filtered;
            let input = if sw > w * 2 && sh > h * 2 {
                filtered = effectcraft_raster::warp::resample(&src, w * 2, h * 2);
                &filtered
            } else {
                &src
            };
            let sx = input.width as f64 / w as f64;
            let sy = input.height as f64 / h as f64;
            for y in 0..h {
                for x in 0..w {
                    let fx = ((x as f64 + 0.5) * sx).clamp(0.5, input.width as f64 - 0.5);
                    let fy = ((y as f64 + 0.5) * sy).clamp(0.5, input.height as f64 - 0.5);
                    let mut expected = input.sample_bicubic(fx, fy);
                    expected[3] = expected[3].min(1.0);
                    assert_eq!(actual.data[actual.idx(x, y)].map(f32::to_bits), expected.map(f32::to_bits));
                }
            }
        }
    }

    #[test]
    fn filtered_crop_matches_staged_alpha_and_main10_at_both_boundaries() {
        use crate::deep::Source;
        use effectcraft_project::render_queue::{Crop, Resize};

        let bg = [0.2, 0.08, 0.5];
        let mut src = Image::new(47, 23);
        for (i, pixel) in src.data.iter_mut().enumerate() {
            let (x, y) = (i % 47, i / 47);
            // An excluded guard band must not shine through the first crop.
            let a = [0.0, 0.0001, 0.27, 1.0, 1.0][(x + y * 2) % 5];
            *pixel = if (3..43).contains(&x) && (1..21).contains(&y) { [-0.2 * a, 1.8 * a, 0.7 * a, a] } else { [8.0, 0.0, 0.0, 1.0] };
        }
        for ((top, left, bottom, right), (w, h)) in [((1, 3, 2, 4), (33, 17)), ((-1, -2, 1, 2), (53, 27)), ((0, 1, 0, 1), (3, 17))] {
            let crop_edges = Crop { enabled: true, top, left, bottom, right, ..Default::default() };
            let resize = Resize { enabled: true, width: w, height: h, lock_aspect: false, quality: ResizeQuality::High };
            let om = OutputModule { crop: crop_edges, resize, ..OutputModule::for_format(OutputFormat::Hevc) };
            let staged = crop(src.clone(), top, left, bottom, right);
            let expected = resize_output(&staged, w, h, resize.quality);
            let actual = run_crop_resize(src.clone(), &om, 1.0);
            assert_eq!((actual.width, actual.height), (w, h));
            for (a, b) in actual.data.iter().zip(&expected.data) {
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits));
            }
            let modes = [(Channels::Alpha, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Premultiplied)];
            for (channels, mode) in modes {
                let still = |img: &Image| Source { img, channels, mode, bg }.still(w, h).0;
                assert_eq!(still(&actual), still(&expected));
            }
            let reference = Source { img: &expected, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
            // Codec padding is black. Transparent crop padding shows the background.
            for (cw, ch) in [(w, h), (w - 1, h - 1), (w + 1, h + 1)] {
                let packed = crate::deep::sink::main10(&src, bg, &om, 1.0, (cw, ch)).expect("direct cropped Main10");
                let clipped = crate::deep::sink::main10_region(&staged, bg, resize, (0, 0, 0, 0), (w, h), (cw, ch)).expect("already cropped");
                let mut y = vec![0; (cw * ch) as usize];
                let mut u = vec![0; (cw.div_ceil(2) * ch.div_ceil(2)) as usize];
                let mut v = u.clone();
                reference.pack::<2, 2>(cw as usize, &mut y, &mut u, &mut v);
                let planes = (y, u, v);
                assert_eq!((packed.y, packed.u, packed.v), planes);
                assert_eq!((clipped.y, clipped.u, clipped.v), planes);
            }
        }
    }

    #[test]
    fn crop_with_large_reduction_keeps_the_two_axis_prefilter() {
        use effectcraft_project::render_queue::{Crop, Resize};

        let mut src = Image::new(32, 26);
        // A single bright column contributes to the box filter but falls
        // outside the four horizontal taps at the final sampling centres.
        for y in 0..src.height {
            src.set(1, y, [0.5, 0.0, 0.0, 0.5]);
        }
        let crop_edges = Crop { enabled: true, top: 1, left: 1, bottom: 1, right: 1, ..Default::default() };
        let resize = Resize { enabled: true, width: 5, height: 4, lock_aspect: false, quality: ResizeQuality::High };
        let om = OutputModule { crop: crop_edges, resize, ..OutputModule::default() };
        let staged = crop(src.clone(), 1, 1, 1, 1);
        let expected = resize_output(&staged, 5, 4, resize.quality);
        assert!(expected.data.iter().any(|p| p[3] > 0.0));
        assert!(crate::deep::sink::main10(&src, [0.0; 3], &om, 1.0, (6, 4)).is_none());
        assert!(run_crop_resize(src, &om, 1.0) == expected);
    }

    /// Match predicted dimensions across crop, padding, ROI scale, aspect locks and resize qualities.
    #[test]
    fn crop_resize_dimensions_match_the_output_module() {
        use effectcraft_project::render_queue::{Crop, OutputModule, Resize};
        let edges = Crop { enabled: true, left: 2, right: 2, ..Default::default() };
        let padding = Crop { enabled: true, left: -2, bottom: -2, ..Default::default() };
        let roi = |rect| Crop { enabled: true, use_roi: true, roi: Some(rect), ..Default::default() };
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            let resize = |width| Resize { enabled: true, width, height: 1, lock_aspect: true, quality };
            for (crop, resize, scale, expected) in [
                (Crop::default(), Resize::default(), 1.0, (8, 6)),
                (edges, Resize::default(), 1.0, (4, 6)),
                (Crop::default(), resize(4), 1.0, (4, 3)),
                (edges, resize(8), 1.0, (8, 12)),
                (padding, resize(5), 1.0, (5, 4)),
                (roi([4.0, 2.0, 8.0, 6.0]), resize(8), 0.5, (8, 6)),
                (roi([1.0, 0.5, 2.0, 1.5]), resize(8), 2.0, (8, 6)),
                (edges, Resize { lock_aspect: false, height: 2, ..resize(5) }, 1.0, (5, 2)),
            ] {
                let output = OutputModule { crop, resize, ..Default::default() };
                assert_eq!(output.frame_size(8, 6, scale), expected);
                let img = run_crop_resize(Image::filled(8, 6, [0.25, 0.0, 0.0, 0.5]), &output, scale);
                assert_eq!((img.width, img.height), expected, "{crop:?}, {resize:?}, scale {scale}");
                assert_eq!(img.data.len(), expected.0 as usize * expected.1 as usize);
            }
        }
    }

    /// Exercise zero/empty inputs, collapsed crops and existing caps on extreme single-axis resizes.
    #[test]
    fn crop_resize_zero_and_extreme_sizes_stay_bounded() {
        use effectcraft_project::render_queue::{Crop, OutputModule, Resize};
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            for (size, crop, width, height, expected) in [
                ((8, 6), Crop::default(), 0, 0, (1, 1)),
                ((8, 1), Crop::default(), u32::MAX, 1, (30_000, 1)),
                ((1, 8), Crop::default(), 1, u32::MAX, (1, 30_000)),
                ((8, 6), Crop { enabled: true, left: 20_000, right: 20_000, ..Default::default() }, 2, 3, (2, 3)),
                ((0, 0), Crop { enabled: true, left: 1, top: 1, ..Default::default() }, 2, 3, (2, 3)),
            ] {
                let output = OutputModule { crop, resize: Resize { enabled: true, width, height, lock_aspect: false, quality }, ..Default::default() };
                let img = run_crop_resize(Image::new(size.0, size.1), &output, 1.0);
                assert_eq!((img.width, img.height), expected);
                assert_eq!(img.data.len(), expected.0 as usize * expected.1 as usize);
                assert!(img.data.iter().all(|p| *p == [0.0; 4]));
            }
        }
    }

    #[test]
    fn owned_crops_match_signed_sampling_and_bound_retained_space() {
        use effectcraft_project::render_queue::Crop;
        let mut source = Image::new(17, 13);
        for (i, p) in source.data.iter_mut().enumerate() {
            *p = [i as f32 - 90.5, -0.0, f32::from_bits(0x7fc0_0000 + i as u32), (i % 5) as f32 / 4.0];
        }
        for (top, left, bottom, right, reuse) in [
            (0, 0, 1, 0, true),  // truncate only
            (1, 0, 1, 0, true),  // overlapping contiguous rows
            (0, 1, 0, 1, true),  // overlap within a row
            (1, 0, 0, 1, true),  // different strides
            (3, 4, 4, 2, false), // retaining the source would waste space
            (-1, 2, 3, -2, false),
            (1, -2, -1, 2, false),
            (0, 17, 0, 0, false),
            (0, -20, 0, 30, false),
            (13, 0, 1, 0, false),
            (0, 16, 0, 4, false),
        ] {
            let crop = Crop { enabled: true, top, left, bottom, right, ..Default::default() };
            let output = OutputModule { crop, ..Default::default() };
            let input = source.clone();
            let storage = input.data.as_ptr();
            let actual = run_crop_resize(input, &output, 1.0);
            assert_eq!(actual.data.as_ptr() == storage, reuse, "{crop:?}");
            assert_eq!((actual.width, actual.height), output.frame_size(source.width, source.height, 1.0));
            assert_eq!(actual.data.len(), actual.width as usize * actual.height as usize);
            for y in 0..actual.height {
                for x in 0..actual.width {
                    let expected = source.get(i64::from(x) + i64::from(left), i64::from(y) + i64::from(top));
                    assert_eq!(actual.data[actual.idx(x, y)].map(f32::to_bits), expected.map(f32::to_bits), "{crop:?} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn crop_and_pad() {
        let mut img = Image::new(4, 3);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [i as f32, 0.0, 0.0, 1.0];
        }
        let c = crop(img.clone(), 1, 1, 0, 1);
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.data[0][0], 5.0);
        let p = crop(img, -1, 0, 0, 0);
        assert_eq!((p.width, p.height), (4, 4));
        assert_eq!(p.data[0], [0.0; 4]);
        assert_eq!(p.data[4][0], 0.0);
        assert_eq!(p.data[5][0], 1.0);
    }
}
