use effectcraft_project::render_queue::AlphaMode;
use effectcraft_raster::yuv::{Frame420, Planes, Yuv420};

use super::frames::content_bounds;
use super::fx_host::MAX_FX_DEPTH;
use super::layers::StyledLayer;
use super::opts::LayerTiming;
use super::{
    Arc, AutoPick, Buf, EffectCtx, EvalCtx, Image, ItemId, ItemKind, Layer, LayerSource, Mat3, MatteKind, Renderer, Tick, cache, color, masks, three_d, vec2,
};

/// Which compositor renders a frame (Project Settings ▸ Video Rendering and Effects).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// The CPU reference compositor (Mercury Software Only).
    #[default]
    Cpu,
    /// The GPU compositor whenever an [`Accelerator`] is attached, whatever the project says.
    Gpu,
    /// The GPU compositor when an [`Accelerator`] is attached and the project's renderer is
    /// Mercury GPU Acceleration (the viewer's choice); the CPU otherwise.
    Auto,
}

impl Backend {
    /// The backend `s` names, whatever case it is written in: the project's own values (`cpu`,
    /// `gpu`, `auto`), the labels Project Settings ▸ Video Rendering and Effects draws
    /// (`GPU Acceleration`, `Software Rendering`) and the older After Effects wording.
    pub fn parse(s: &str) -> Option<Backend> {
        match s.to_ascii_lowercase().as_str() {
            "cpu" | "software" | "mercury software only" | "software rendering" => Some(Backend::Cpu),
            "gpu" | "mercury gpu acceleration" | "gpu acceleration" => Some(Backend::Gpu),
            "auto" => Some(Backend::Auto),
            _ => None,
        }
    }
}

/// An accelerator's device memory, to size how many frames an export renders on it at once
/// (see [`Accelerator::frame_memory`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameMemory {
    /// Bytes the accelerator may use (a conservative share of the device, not its free memory).
    pub budget: u64,
    /// The most its allocator has held while frames rendered (one frame's working memory
    /// included).
    pub peak: u64,
    /// Bytes of that peak one frame needed (what it released again), or the whole budget once
    /// frames have had to wait for memory.
    pub frame: u64,
    /// Bytes long-lived caches (uploaded layers) may still grow by.
    pub reserve: u64,
}

/// One effect of a GPU effect chain (see [`Accelerator::effects`]).
pub struct FxStep<'x> {
    pub spec: &'static effectcraft_effects::EffectSpec,
    pub ctx: EffectCtx<'x>,
}

/// A frame of 4:2:0 planes an accelerator works on ([`Accelerator::comp_frame_yuv420`]): its
/// commands are with the device, so the caller can start another frame before it waits for this one.
pub struct Pending420<'a, T = Frame420>(Box<dyn FnOnce() -> Option<T> + Send + 'a>);

/// Ten-bit output can take either byte or floating-point RGB. Only the former
/// has an RGB quantisation step that can be dithered.
#[derive(Clone, Copy)]
pub enum Conversion420 {
    Rgb8(Yuv420),
    Main10,
}

impl Conversion420 {
    pub fn output(self) -> Yuv420 {
        match self {
            Self::Rgb8(to) => to,
            Self::Main10 => effectcraft_raster::yuv::Codes420::Ten.into(),
        }
    }
}

/// Output-module filtering of a complete premultiplied render before surface packing.
#[derive(Clone, Copy, Debug)]
pub struct SurfaceResize {
    pub size: (u32, u32),
    pub quality: effectcraft_project::render_queue::ResizeQuality,
}

impl SurfaceResize {
    /// Single-pass scales only. Larger reductions can need a box prefilter.
    /// The bound also keeps doubled pixel-centre numerators within u32.
    pub fn supported(self, source: (u32, u32)) -> bool {
        let axis = |src: u32, dst: u32| (1..=32768).contains(&src) && (1..=32768).contains(&dst) && src <= 2 * dst;
        source != self.size && axis(source.0, self.size.0) && axis(source.1, self.size.1)
    }
}

/// A completed tight hardware input. The owner keeps the mapping immutable
/// and the producer credit pinned until the last picture reference drops.
/// No device or platform handle crosses the renderer boundary.
pub struct SurfaceLease {
    pub format: effectcraft_raster::yuv::surface::Format,
    pub size: (u32, u32),
    pub storage: Box<dyn AsRef<[u8]> + Send + Sync>,
}

impl SurfaceLease {
    pub fn bytes(&self) -> &[u8] {
        self.storage.as_ref().as_ref()
    }
}

impl<'a, T> Pending420<'a, T> {
    /// A frame that `finish` waits for.
    pub fn new(finish: impl FnOnce() -> Option<T> + Send + 'a) -> Self {
        Pending420(Box::new(finish))
    }
    /// Wait for the planes. `None`: the frame failed (render it on the CPU).
    pub fn finish(self) -> Option<T> {
        (self.0)()
    }
}

/// Byte outputs of a full progressive movie frame. Colour may be dithered
/// before quantization. Coverage is always full resolution and undithered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MoviePack {
    Over([f32; 3]),
    Rgba(AlphaMode),
    Matte,
    /// Mean-colour BT.709 limited-range 4:2:0 with a separate coverage plane.
    Vp9Alpha(AlphaMode),
}

pub enum MovieBytes {
    Rgba(Vec<u8>),
    Vp9Alpha(Planes<u8>, Vec<u8>),
}

/// Low-aligned limited-range BT.709 samples, packed straight from a float render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterFormat {
    Yuv422p10,
    Yuv444p12,
}

/// Integer window on the completed render, in scaled composition pixels.
/// The plane size gives the extent. Exterior samples are transparent black.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MasterCrop {
    pub source: (u32, u32),
    pub origin: (i32, i32),
}

/// Tight host planes owned by the encoder. Chroma has full height and
/// either full width or ceil(width / 2). Only 444 can carry coverage.
pub struct MasterPlanes<'a> {
    pub size: (u32, u32),
    pub format: MasterFormat,
    pub y: &'a mut [u16],
    pub cb: &'a mut [u16],
    pub cr: &'a mut [u16],
    pub alpha: Option<&'a mut [u16]>,
}

/// Cumulative context counters. Include trials and concurrent users of
/// this device. Mapping a span need not copy it. Elapsed times may overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MovieTraffic {
    pub float_bytes: u64,
    pub packed_dispatches: u64,
    pub held_pixels: u64,
    pub staging_bytes: u64,
    pub map_requests: u64,
    pub map_bytes: u64,
    pub view_wait_ns: u64,
    pub host_copy_bytes: u64,
    pub host_copy_ns: u64,
    pub leased_bytes: u64,
    pub device_surfaces: u64,
}

impl MovieTraffic {
    /// Refuse a reset instead of attributing prior context traffic to this interval.
    pub fn since(self, old: Self) -> Option<Self> {
        Some(Self {
            float_bytes: self.float_bytes.checked_sub(old.float_bytes)?,
            packed_dispatches: self.packed_dispatches.checked_sub(old.packed_dispatches)?,
            held_pixels: self.held_pixels.checked_sub(old.held_pixels)?,
            staging_bytes: self.staging_bytes.checked_sub(old.staging_bytes)?,
            map_requests: self.map_requests.checked_sub(old.map_requests)?,
            map_bytes: self.map_bytes.checked_sub(old.map_bytes)?,
            view_wait_ns: self.view_wait_ns.checked_sub(old.view_wait_ns)?,
            host_copy_bytes: self.host_copy_bytes.checked_sub(old.host_copy_bytes)?,
            host_copy_ns: self.host_copy_ns.checked_sub(old.host_copy_ns)?,
            leased_bytes: self.leased_bytes.checked_sub(old.leased_bytes)?,
            device_surfaces: self.device_surfaces.checked_sub(old.device_surfaces)?,
        })
    }
}

/// A GPU (or other hardware) backend for the compositor. The CPU [`Renderer`] stays the
/// reference: an accelerator renders what it supports and returns `None` for the rest, which
/// then runs on the CPU. Implemented by `effectcraft-gpu`.
pub trait Accelerator: Send + Sync {
    /// Read existing counters without submitting work or waiting for the GPU.
    fn movie_traffic(&self) -> Option<MovieTraffic> {
        None
    }

    /// Adapter / backend name for status readouts ("Apple M2 (Metal)").
    fn name(&self) -> String;

    /// What its pixels go by: another device or driver may round another way. For pictures kept
    /// from one session to the next.
    fn build(&self) -> String {
        self.name()
    }
    /// Render a top-level comp frame (what [`Renderer::comp_frame`] returns). `None` = not
    /// handled (the CPU renders it).
    fn comp_frame(&self, r: &Renderer, comp: ItemId, t: Tick) -> Option<Image>;
    /// How many pending 4:2:0 frames fit in `budget` bytes of device buffers.
    /// Callers can always try a single frame and fall back if it is declined.
    /// Without memory reporting (`u64::MAX`), preserve the existing one-frame lookahead.
    fn yuv420_slots(&self, _w: u32, _h: u32, _to: Yuv420, budget: u64) -> usize {
        if budget == u64::MAX { 2 } else { 1 }
    }
    /// Start a top-level comp frame like [`Self::comp_frame`], composited over `bg` and converted
    /// to an encoder's 4:2:0 planes (`to.over`). Every code is within one level of the CPU
    /// conversion of the same frame, or four at 10 bits, where one 8-bit step of a colour is that
    /// many codes (a driver's arithmetic may move a value near a rounding boundary). `None` = not
    /// handled (the caller renders and converts on the CPU).
    fn comp_frame_yuv420(&self, _r: &Renderer, _comp: ItemId, _t: Tick, _bg: [f32; 3], _to: Yuv420) -> Option<Pending420<'_>> {
        None
    }
    /// Like [`Self::comp_frame_yuv420`], but composite in float and convert directly to
    /// limited-range BT.709 4:2:0 without RGB8 rounding or dither. Return low-aligned ten-bit
    /// words (Y 64–940, U/V 64–960), within one code of the CPU float conversion. A backend
    /// supporting only the byte RGB route must decline, even if it can write ten-bit words.
    fn comp_frame_main10(&self, _r: &Renderer, _comp: ItemId, _t: Tick, _bg: [f32; 3]) -> Option<Pending420<'_>> {
        None
    }
    /// Resize the premultiplied render before planar conversion. Preserve
    /// the distinct byte and float rounding contracts above, even when both
    /// produce ten-bit output. Decline unsupported filters or sizes.
    fn comp_frame_resized_yuv420(
        &self,
        _r: &Renderer,
        _comp: ItemId,
        _t: Tick,
        _bg: [f32; 3],
        _conversion: Conversion420,
        _resize: SurfaceResize,
    ) -> Option<Pending420<'_>> {
        None
    }
    /// Like the corresponding planar operation, but return a completed
    /// read-only mapping of tight limited BT.709 Y then interleaved CbCr.
    /// P010LE takes the float route with codes in the high ten bits.
    /// Decline before rendering if a producer credit is unavailable.
    fn comp_frame_surface(
        &self,
        _r: &Renderer,
        _comp: ItemId,
        _t: Tick,
        _bg: [f32; 3],
        _format: effectcraft_raster::yuv::surface::Format,
    ) -> Option<Pending420<'_, SurfaceLease>> {
        None
    }
    /// A native surface whose mapping cannot stay pinned may still be
    /// delivered as tight owned bytes. Decline to retain the planar fallback.
    fn comp_frame_surface_copy(
        &self,
        _r: &Renderer,
        _comp: ItemId,
        _t: Tick,
        _bg: [f32; 3],
        _format: effectcraft_raster::yuv::surface::Format,
    ) -> Option<Pending420<'_, Vec<u8>>> {
        None
    }
    /// Pack only the byte input requested by the encoder. Decline if a full
    /// frame cannot be returned. A deep encoder has a separate input contract.
    fn comp_frame_movie8(&self, _r: &Renderer, _comp: ItemId, _t: Tick, _to: MoviePack, _dither: bool) -> Option<MovieBytes> {
        None
    }

    /// Render and fill all requested planes without byte quantization or
    /// dither. The colour tolerance is one output code. Alpha uses the
    /// full 12-bit range. On a decline the caller discards the entire frame.
    fn comp_frame_master(&self, _r: &Renderer, _comp: ItemId, _t: Tick, _to: MoviePack, _dst: MasterPlanes<'_>) -> Option<()> {
        None
    }

    /// Crop before the requested alpha conversion or chroma subsampling.
    /// Separate admission keeps native-only accelerators from accepting
    /// a shifted window whose dimensions happen to match the original.
    fn comp_frame_master_crop(&self, _r: &Renderer, _comp: ItemId, _t: Tick, _to: MoviePack, _crop: MasterCrop, _dst: MasterPlanes<'_>) -> Option<()> {
        None
    }

    /// Check the selected device's mapped packing against a CPU reference
    /// before an encoder elects to borrow half-size output automatically.
    /// Accelerators without a parity probe stay on the ordinary input path.
    fn probe_half_surface(&self, _format: effectcraft_raster::yuv::surface::Format, _resize: SurfaceResize) -> bool {
        false
    }

    /// Like [`Self::comp_frame_surface`], with the output module's resize before
    /// compositing over the background. Decline if the requested filter is unavailable.
    fn comp_frame_resized_surface(
        &self,
        _r: &Renderer,
        _comp: ItemId,
        _t: Tick,
        _bg: [f32; 3],
        _format: effectcraft_raster::yuv::surface::Format,
        _resize: SurfaceResize,
    ) -> Option<Pending420<'_, SurfaceLease>> {
        None
    }
    /// When a resized surface cannot stay mapped, a temporary readback
    /// slot can still deliver the same tight NV12 or P010LE bytes. Return
    /// the slot before publishing the owned picture.
    fn comp_frame_resized_surface_copy(
        &self,
        _r: &Renderer,
        _comp: ItemId,
        _t: Tick,
        _bg: [f32; 3],
        _format: effectcraft_raster::yuv::surface::Format,
        _resize: SurfaceResize,
    ) -> Option<Pending420<'_, Vec<u8>>> {
        None
    }

    /// The accelerator implements effect `id` with the CPU effect's semantics.
    fn supports_effect(&self, id: &str) -> bool;
    /// Run a chain of supported effects on `buf`, clamping and quantising to `levels` after
    /// every effect when set (8/16 bpc). `None` = not handled.
    fn effects(&self, chain: &[FxStep], buf: &Buf, levels: Option<f32>) -> Option<Buf>;
    /// Return the number of completed steps and their pixels. A shorter prefix means
    /// the next step declined its settings and must run on the CPU. None means no progress.
    /// With `original_input`, the upload is also the original for every composite
    /// in this run. A resumed run must take its original from the effect host.
    fn effects_prefix(&self, chain: &[FxStep], buf: &Buf, levels: Option<f32>, _original_input: bool) -> Option<(usize, Buf)> {
        self.effects(chain, buf, levels).map(|out| (chain.len(), out))
    }
    /// Rasterise and shade an Advanced 3D scene at its raster size (depth buffer, PBR, image
    /// based light, shadow maps), with the CPU rasteriser's semantics
    /// ([`three_d::adv::raster::render`]). `None` = not handled (the CPU renders it).
    fn raster_3d(&self, _scene: &three_d::adv::Scene) -> Option<three_d::adv::Target> {
        None
    }
    /// Render a whole prepared Advanced 3D run (every motion-blur sub-sample rasterised and
    /// resolved, averaged, depth of field, encoding) with [`three_d::adv::render_prepared`]'s
    /// semantics. `None` = not handled (the CPU path runs, using [`Self::raster_3d`]).
    fn render_3d(&self, _run: &three_d::adv::Prepared) -> Option<three_d::adv::Rendered> {
        None
    }
    /// A particle simulation backend (GPU particles) for the stepped particle effects, with
    /// the CPU simulation's semantics. `None` = they simulate on the CPU.
    fn particles(&self) -> Option<&dyn effectcraft_effects::psim::ParticleSim> {
        None
    }
    /// A hardware backend for Content-Aware Fill's stages (the GPU compositor's kernels), with
    /// the CPU fill's semantics. `None` = the fill runs on the CPU.
    ///
    /// The fill's input frames are read back to the CPU before it runs (analyses render on the
    /// CPU by design, see `effectcraft_engine::background::offload::job_accel`), so a backend
    /// here is about the fill's own work — PatchMatch and the flow's block matching today, one
    /// stage at a time as each pays (`effectcraft_gpu::inpaint`) — not about compositing.
    fn inpaint(&self) -> Option<&dyn effectcraft_raster::inpaint::FillBackend> {
        None
    }
    /// Timing history [`Backend::Auto`] uses to send each comp's top-level frames to the
    /// faster compositor. `None` = Auto always tries the accelerator first.
    fn auto_pick(&self) -> Option<&AutoPick> {
        None
    }
    /// The device memory budget and use, after at least one frame rendered: what an export
    /// sizes its frames in flight by. `None` where it isn't known (no allocator report, no
    /// budget): the export then renders one frame at a time.
    fn frame_memory(&self) -> Option<FrameMemory> {
        None
    }
    /// An optional working-set estimate for GPU scheduling on shared memory
    /// when no allocator report exists. The caller supplies the render canvas
    /// before output crop or resize and must also check available host memory.
    /// Keep estimates out of CPU measurements and the device allocator gate.
    fn shared_frame_estimate(&self, _canvas: (u32, u32)) -> Option<FrameMemory> {
        None
    }
    /// Whether the accelerator can still render frames. `false` once it has stopped for good
    /// (its device was lost or retired): every frame it is asked for falls back to the CPU, so
    /// callers that limit frames in flight for it can stop doing so.
    fn available(&self) -> bool {
        true
    }
    /// Deferred readbacks: where a GPU readback cannot be waited for (WebGPU in a browser
    /// worker), a frame renders in *passes*. A readback the accelerator does not have yet is
    /// started, the step returns a cheap placeholder and the pass is marked missed
    /// ([`Self::pass_missed`]); the caller waits for the readbacks in flight (asynchronously)
    /// and renders the frame again, and the steps whose results arrived are served from them.
    /// The frame is done after a pass with no miss. `frame_begin` forgets the previous frame's
    /// results, `pass_begin` clears the miss. Synchronous accelerators never miss.
    fn frame_begin(&self) {}
    fn pass_begin(&self) {}
    /// A rendered comp frame is done (the GPU pool ages sizes no frame asks for, and evicts
    /// only those once full). The multi-frame render paths call it once per comp frame:
    /// [`crate::passes::comp_frame`] (exports; a field-rendered output frame is two), the
    /// export's 4:2:0 frames ([`Accelerator::comp_frame_yuv420`]), remote frames and the
    /// preview workers. One-off renders (`Session::render`, single-frame export,
    /// thumbnails) don't, so they don't advance the pool's clock. Without it the pool never
    /// finds a stale size and keeps its first sizes, dropping newcomers.
    fn frame_end(&self) {}
    /// A software frame finished without asking this accelerator for work.
    /// Backends with a shared device can age their caches without waiting for
    /// other users of the queue. A GPU attempt followed by CPU fallback still
    /// calls [`Self::frame_end`].
    fn cpu_frame_end(&self) {
        self.frame_end();
    }
    /// A render of many frames (an export) starts: [`Self::frame_memory`] measures its frames
    /// from here, not those the viewer or an earlier export rendered on the same device. Every
    /// job of a Render Queue run calls it.
    fn render_begin(&self) {}
    /// A render of many frames (an export) is done: drop what is kept only to speed up the
    /// next frame (pooled working textures). Exports call it, even when they fail, panic or
    /// are dropped; other multi-frame paths (preview, remote frames) don't, so there the pool
    /// keeps up to its budget until the next export ends.
    fn render_end(&self) {}
    fn pass_missed(&self) -> bool {
        false
    }
    /// Raised from a pass's first miss to its end (results computed meanwhile may hold
    /// placeholders): give it to [`LayerCache::set_gate`] so they are not cached.
    fn miss_gate(&self) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        None
    }
    /// With deferred readbacks: a future that resolves once the readbacks in flight have
    /// landed (the browser delivers them from its event loop; natively the device is polled
    /// before it returns, so the future is ready). `None` = nothing to wait for. See
    /// [`passes::in_passes`].
    fn settle(&self) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + '_>>> {
        None
    }
}

/// Where an effect stack runs (see [`Renderer::run_effects_on`]): a CPU buffer, or an image
/// resident on an accelerator.
pub trait FxTarget {
    /// Run a chain of accelerator-supported effects (quantising after each to the bit depth).
    /// `false` = not handled: the effects then run one by one through [`FxTarget::cpu`].
    fn gpu(&mut self, steps: &[FxStep]) -> bool;
    /// Commit the completed prefix. If shorter than the run, the next effect declined.
    /// Targets that only support atomic runs leave their input unchanged on failure.
    /// `original_input` has the same meaning as in [`Accelerator::effects_prefix`].
    fn gpu_prefix(&mut self, steps: &[FxStep], _original_input: bool) -> usize {
        if self.gpu(steps) { steps.len() } else { 0 }
    }
    /// Run one CPU effect: `f` maps the buffer.
    fn cpu(&mut self, f: &mut dyn FnMut(Buf) -> Buf);
    /// Snapshot the aligned stack input for effects that composite the original.
    /// A resident target may keep its own image and return None until a CPU fallback.
    fn capture_original(&mut self) -> Option<Buf> {
        let mut original = None;
        self.cpu(&mut |buf| {
            original = Some(buf.clone());
            buf
        });
        original
    }
    /// Materialise a deferred snapshot. A target that cannot do so must decline
    /// the stack so the caller can restart with the correct source.
    fn read_original(&mut self) -> Option<Buf> {
        None
    }
    /// Grow the buffer to cover its whole layer rectangle (`size` layer pixels from its own
    /// corner, the `layer_size` handed to effects), as [`effectcraft_effects::Buf::cover`].
    /// Authored buffers (text, shapes) only span their painted content; this gives the stack
    /// the room a sized source's buffer already has (#659).
    fn cover(&mut self, size: [f64; 2]) {
        self.cpu(&mut |mut buf| {
            buf.cover(size);
            buf
        });
    }
    /// Give the buffer the pixel-grid phase the layer rectangle's cover would
    /// ([`effectcraft_effects::Buf::align`]): grows left/top by less than 64 pixels.
    fn align(&mut self, size: [f64; 2]) {
        self.cpu(&mut |mut buf| {
            buf.align(size);
            buf
        });
    }
}

/// The CPU effect target (GPU chains go through [`Accelerator::effects`]: upload, readback).
pub(crate) struct CpuFx<'a> {
    pub(crate) accel: Option<&'a dyn Accelerator>,
    pub(crate) levels: Option<f32>,
    pub(crate) buf: Option<Buf>,
}

impl FxTarget for CpuFx<'_> {
    fn gpu(&mut self, steps: &[FxStep]) -> bool {
        let (Some(a), Some(b)) = (self.accel, &self.buf) else { return false };
        match a.effects(steps, b, self.levels) {
            Some(out) => {
                self.buf = Some(out);
                true
            }
            None => false,
        }
    }
    fn gpu_prefix(&mut self, steps: &[FxStep], original_input: bool) -> usize {
        let (Some(a), Some(b)) = (self.accel, &self.buf) else { return 0 };
        let Some((done, out)) = a.effects_prefix(steps, b, self.levels, original_input) else { return 0 };
        self.buf = Some(out);
        done
    }
    fn cpu(&mut self, f: &mut dyn FnMut(Buf) -> Buf) {
        if let Some(b) = self.buf.take() {
            self.buf = Some(f(b));
        }
    }
}

/// Hooks for accelerated compositors (`effectcraft-gpu`): the pieces of the CPU walk they reuse
/// or fall back to. The CPU compositor itself is [`Renderer::comp_frame_cpu`].
impl<'a> Renderer<'a> {
    /// The project's colour pipeline.
    pub fn pipe(&self) -> color::Pipe {
        self.pipe
    }

    /// The colour pipeline of the top-level output steps: the project's, with no HDR step under
    /// [`crate::RenderOpts::skip_hdr_step`] (the consumer decodes with
    /// [`color::Pipe::output_linear`] or applies the step itself).
    pub fn output_pipe(&self) -> color::Pipe {
        if self.opts.skip_hdr_step { self.pipe.without_hdr_step() } else { self.pipe }
    }

    /// Nesting depth (0 = the top-level comp).
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// The auxiliary 3D channels of comp `comp_id` at comp time `t` (depth, layer IDs, normals,
    /// UVs, Cryptomatte; see `three_d::compose::aux_pass`), at the renderer's output scale.
    pub fn comp_aux(&self, comp_id: ItemId, t: Tick) -> Option<effectcraft_raster::AuxChannels> {
        let ctx = self.eval_ctx(comp_id, t)?;
        Some(three_d::compose::aux_pass(self, &ctx))
    }

    /// The auxiliary channels effects on `layer` read ([`EffectHost::aux`]): its multi-layer
    /// OpenEXR footage's at the layer's source time (Time Remap included), or a precomp's
    /// generated 3D channels at its nested time. `None` for other layers.
    pub fn layer_aux(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.layer_aux_with(ctx, layer, &self.layer_aux_need(ctx, layer))
    }

    /// [`Renderer::layer_aux`] of what `need` reads (a footage layer's channels; a precomp's
    /// generated channels are all made anyway).
    pub fn layer_aux_with(&self, ctx: &EvalCtx, layer: &Layer, need: &effectcraft_raster::channels3d::AuxNeed) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        match &layer.source {
            LayerSource::Footage { item } => {
                let item = ctx.media_item(layer, *item);
                let ItemKind::Footage(f) = &self.project.item(item)?.kind else { return None };
                // Only what the layer's effects read (#3271).
                let a = self.read(|| self.footage.aux_for(item, f, ctx.source_time(layer), need))?;
                // Aux pixels per layer pixel (the layer is the footage at its nominal size). The
                // planes are only copied when that changes the scale.
                let scale = a.width as f64 / f.width as f64;
                if f.width > 0 && a.width > 0 && a.scale != scale {
                    let mut a = (*a).clone();
                    a.scale = scale;
                    return Some(Arc::new(a));
                }
                Some(a)
            }
            LayerSource::Comp { item } => {
                if self.depth > MAX_FX_DEPTH || self.project.comp_contains(*item, ctx.comp_id) {
                    return None;
                }
                // The precomp follows this comp's Enable Motion Blur switch as its rendered
                // pixels do, so its channels (Coverage) match them.
                let sub = Renderer { inherited: self.inherited_into(ctx), ..self.nested() };
                sub.comp_aux(*item, ctx.nested_time(layer)).map(Arc::new)
            }
            _ => None,
        }
    }

    /// What the enabled effects of `layer` read of its auxiliary channels at the context time
    /// ([`effectcraft_effects::aux_needs`], #3271): the union of their lookups (none when no
    /// effect reads them).
    pub fn layer_aux_need(&self, ctx: &EvalCtx, layer: &Layer) -> effectcraft_raster::channels3d::AuxNeed {
        use effectcraft_raster::channels3d::AuxNeed;
        let mut need: Option<AuxNeed> = None;
        for g in layer.effects().into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
            let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { continue };
            if !effectcraft_effects::reads_aux(effect) {
                continue;
            }
            let params = effectcraft_effects::flatten_params(g, &mut |pr| ctx.value(layer, pr));
            let one = effectcraft_effects::aux_need(effect, &params);
            need = Some(match need {
                Some(n) => n.union(one),
                None => one,
            });
        }
        need.unwrap_or(AuxNeed::Lookups(vec![]))
    }

    /// Evaluation context of comp `comp_id` at comp time `t`.
    pub fn eval_ctx(&self, comp_id: ItemId, t: Tick) -> Option<EvalCtx<'a>> {
        Some(self.ctx(comp_id, self.project.comp(comp_id)?, t))
    }

    /// The visibility switches are constant for a batch. In/out points
    /// still have to be tested at each sample.
    pub(crate) fn includes_video(&self, layer: &Layer, any_solo: bool) -> bool {
        layer.has_video() && !layer.environment && (!any_solo || layer.switches.solo) && (self.opts.guides || !layer.switches.guide)
    }

    /// The layers drawn at the context time, bottom to top (solo, guides and visibility
    /// applied).
    pub fn visible_layers(&self, ctx: &EvalCtx<'a>) -> Vec<&'a Layer> {
        if let Some(visible) = self.planned_visible(ctx) {
            return visible;
        }
        let any_solo = ctx.comp.any_solo();
        ctx.comp.layers.iter().rev().filter(|l| l.is_active_at(ctx.time) && self.includes_video(l, any_solo)).collect()
    }

    /// Draw a run of consecutive 3D layers into `canvas` (CPU).
    pub fn draw_3d_run(&self, ctx: &EvalCtx<'a>, run: &[&Layer], canvas: &mut Image) {
        three_d::compose::draw_run(self, ctx, run, canvas);
    }

    /// A run of consecutive 3D layers prepared for an accelerator (planes, lights, shadow
    /// casters; see [`three_d::Run3d`]) at output size `out`. `None` = draw it with
    /// [`Self::draw_3d_run`] (adjustment or wireframe layers in the run, Advanced 3D).
    pub fn prepare_3d_run(&self, ctx: &EvalCtx<'a>, run: &[&Layer], out: (u32, u32)) -> Option<three_d::Run3d> {
        three_d::compose::gpu_run(self, ctx, run, out)
    }

    /// Like [`Self::prepare_3d_run`], retaining absolute track matte windows
    /// for accelerators that can sample a constant outside each rectangle.
    pub fn prepare_3d_run_windowed(&self, ctx: &EvalCtx<'a>, run: &[&Layer], out: (u32, u32)) -> Option<three_d::Run3d<three_d::Matte3d>> {
        three_d::compose::gpu_run_windowed(self, ctx, run, out)
    }

    /// A run of consecutive 3D layers of an Advanced 3D comp prepared for an accelerator's
    /// compositor ([`three_d::adv::Prepared`]): rendered as one scene and composited (Normal,
    /// premultiplied over) onto the canvas. `None` = not an Advanced 3D comp, or a layer needs the
    /// 2D compositing path (blend mode, track matte, Preserve Transparency): draw it with
    /// [`Self::draw_3d_run`].
    pub fn prepare_adv_run<'p>(&'p self, ctx: &'p EvalCtx<'a>, run: &'p [&'p Layer], out: (u32, u32)) -> Option<three_d::adv::Prepared<'p, 'a>> {
        three_d::adv::prepare_run(self, ctx, run, out)
    }

    /// A run of consecutive 3D layers of an Advanced 3D comp whose layers need the 2D
    /// compositing path (blend mode, track matte, Preserve Transparency), split for an
    /// accelerator's compositor ([`three_d::adv::SplitRun`]). `None` = [`Self::prepare_adv_run`]
    /// covers it, or it isn't an Advanced 3D run.
    pub fn split_adv_run<'p>(&'p self, ctx: &'p EvalCtx<'a>, run: &'p [&'p Layer], out: (u32, u32)) -> Option<three_d::adv::SplitRun<'p, 'a>> {
        three_d::adv::split_run(self, ctx, run, out)
    }

    /// Whether the comp's 3D layers draw with the Advanced 3D renderer.
    pub fn is_adv3d(&self, ctx: &EvalCtx) -> bool {
        three_d::adv::active(self, ctx)
    }

    /// An Environment Light Background layer ready to draw on an accelerator
    /// ([`three_d::SkyDraw`]; the CPU draws it in `draw_3d_run`). `None` = nothing to draw.
    pub fn sky_draw(&self, ctx: &EvalCtx, layer: &Layer) -> Option<three_d::SkyDraw> {
        three_d::compose::sky_draw(self, ctx, layer)
    }

    /// The pixels a Wireframe-quality layer sets (white, opaque) on a `size` canvas: its
    /// bounds' outline, one pixel wide. Empty when the layer has no bounds.
    pub fn wireframe_pixels(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Vec<(u32, u32)> {
        let Some(b) = content_bounds(ctx, layer) else { return vec![] };
        let s = self.opts.scale;
        let (l2c, _) = ctx.layer_to_comp(layer);
        let m = Mat3::scale(vec2(s, s)) * self.outer.map_or(l2c, |o| o * l2c);
        let c = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| m.apply(vec2(x, y)));
        let (w, h) = (size.0 as i64, size.1 as i64);
        let mut out = vec![];
        for i in 0..4 {
            let (p, q) = (c[i], c[(i + 1) % 4]);
            let n = ((q.x - p.x).abs().max((q.y - p.y).abs()) * 2.0).ceil().clamp(1.0, 1.0e5) as usize;
            for j in 0..=n {
                let t = j as f64 / n as f64;
                let (x, y) = ((p.x + (q.x - p.x) * t).floor() as i64, (p.y + (q.y - p.y) * t).floor() as i64);
                if x >= 0 && y >= 0 && x < w && y < h {
                    out.push((x as u32, y as u32));
                }
            }
        }
        out
    }

    /// Run the layer's effect stack on `target` (an accelerator's resident image): GPU-capable
    /// runs through [`FxTarget::gpu`], the others through [`FxTarget::cpu`], with the CPU's
    /// parameters and environment. `adjustment`: the stack runs on the comp below (adjustment
    /// layers).
    pub fn run_effects_on(&self, ctx: &EvalCtx, layer: &Layer, adjustment: bool, target: &mut dyn FxTarget) {
        // `target` is used as it is: the comp below for adjustment layers (the callers).
        let stack = crate::pipeline::EffectStack { first: 0, adjustment, window: None, limit: usize::MAX, origin: [0.0; 2] };
        self.run_effect_stack(ctx, layer, stack, None, target);
    }

    /// [`Renderer::run_effects_on`] for a (non-adjustment) layer's own pixels: `target` holds
    /// them in effect space (as [`Renderer::layer_input`] hands them out) and the result stays
    /// there. Returns the effect-space origin in layer coordinates (rebase by its negation).
    pub fn run_layer_effects_on(&self, ctx: &EvalCtx, layer: &Layer, target: &mut dyn FxTarget) -> [f64; 2] {
        let origin = ctx.effect_bounds(layer).1;
        let stack = crate::pipeline::EffectStack { first: 0, adjustment: false, window: None, limit: usize::MAX, origin };
        self.run_effect_stack(ctx, layer, stack, None, target);
        origin
    }

    /// An adjustment layer's footprint (its source with masks applied, layer space): where
    /// its effects show. `None` = the layer changes nothing.
    pub fn adjustment_footprint(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<Buf>> {
        // Cached, so an accelerator sees the same buffer (and uploads it once) every frame.
        let key = self.cache.and_then(|_| cache::footprint_key(ctx, layer, self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer)));
        // (a footage layer read in part is never kept under a whole layer's key, #3271)
        let key = key.filter(|_| !self.reads_footage_rows(ctx, layer));
        let key = self.mask_gate_key(ctx, layer, self.clipped_key(ctx, layer, key));
        if let Some((b, _)) = self.cached(key) {
            return Some(b);
        }
        let (foot, files) = self.recorded(key, |r| {
            // (what the masks' expressions read, at shutter times too, goes to the buffer's files)
            let ctx = &r.with_reads(ctx);
            let mut foot = r.source(ctx, layer)?;
            let _ = masks::apply(ctx, layer, &mut foot, r.mask_blur(ctx, layer));
            Some(foot)
        });
        // The buffer the cache keeps (another worker's, if it kept one first).
        Some(self.keep(key, Arc::new(foot?), &files).0)
    }

    /// Draw one 2D layer into `canvas` on the CPU (any kind: adjustment, wireframe, styled…).
    pub fn draw_layer_cpu(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Image) {
        self.draw_layer(ctx, layer, canvas, false);
    }

    /// The layer's finished buffers (styles included) in the blending space.
    pub fn styled_layer(&self, ctx: &EvalCtx, layer: &Layer) -> Option<StyledLayer> {
        let mut timing = self.profile.map(|_| LayerTiming { depth: self.depth, layer: layer.name.clone(), ..Default::default() });
        let t0 = web_time::Instant::now();
        let st = self.styled(ctx, layer, timing.as_mut()).map(|st| self.styled_to_blend(st));
        if let (Some(prof), Some(mut timing)) = (self.profile, timing) {
            timing.process_ms = t0.elapsed().as_secs_f64() * 1e3;
            if let Ok(mut v) = prof.lock() {
                v.push(timing);
            }
        }
        st
    }

    /// Opacity the layer composites with (its Opacity × collapsed precomps' opacity).
    pub fn layer_opacity(&self, ctx: &EvalCtx, layer: &Layer) -> f32 {
        ctx.opacity(layer) as f32 * self.opacity_mul
    }

    /// The layer's track matte layer and kind, if it has a valid one.
    pub fn track_matte<'c>(&self, ctx: &EvalCtx<'c>, layer: &Layer) -> Option<(&'c Layer, MatteKind)> {
        layer.track_matte.and_then(|tm| ctx.comp.layer(tm.layer).filter(|m| m.id != layer.id).map(|m| (m, tm.kind)))
    }
}
