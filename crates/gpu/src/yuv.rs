//! Export frames converted on the device to the encoder's 4:2:0 planes ([`Yuv420`], see
//! `shaders/yuv.wgsl`): a 4K frame reads back 12 MB of planes (25 MB at 10 bits) instead of
//! 133 MB of RGBA f32, and the CPU skips packing it to RGBA8 and converting that.

use std::sync::{Arc, Mutex, Weak};

use effectcraft_project::ItemId;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use effectcraft_render::{Pending420, Renderer, SurfaceResize};
use effectcraft_time::Tick;
use wgpu::util::DeviceExt;

use crate::context::{Enc, GpuImage};
use crate::walk;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod lease;
#[cfg(not(target_arch = "wasm32"))]
mod surface;

#[cfg(not(target_arch = "wasm32"))]
mod bgra;
mod damage;
mod master;
mod movie8;
mod traffic;
use traffic::Path;
pub use traffic::{PackedPathTraffic, PackedTraffic};

pub(crate) struct YuvPipe {
    #[cfg(not(target_arch = "wasm32"))]
    composite: [std::sync::OnceLock<Option<surface::CompositePipe>>; 9],
    #[cfg(not(target_arch = "wasm32"))]
    materialize_tail: bool,
    #[cfg(not(target_arch = "wasm32"))]
    bgra: Option<bgra::Control>,
    bgl: wgpu::BindGroupLayout,
    pipe: wgpu::ComputePipeline,
    master: std::sync::OnceLock<Option<wgpu::ComputePipeline>>,
    movie8: std::sync::OnceLock<Option<wgpu::ComputePipeline>>,
    #[cfg(not(target_arch = "wasm32"))]
    surface: [[std::sync::OnceLock<Result<wgpu::ComputePipeline, String>>; 3]; 2],
    #[cfg(not(target_arch = "wasm32"))]
    admission: surface::Admission,
    pool: Arc<Mutex<Pool>>,
    traffic: Mutex<PackedTraffic>,
}

impl YuvPipe {
    pub(crate) fn new(device: &wgpu::Device) -> Result<YuvPipe, String> {
        crate::context::init_resource(device, "yuv420", || {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("yuv420"),
                source: wgpu::ShaderSource::Wgsl(include_str!("shaders/yuv.wgsl").into()),
            });
            let storage =
                wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None };
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("yuv420"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::COMPUTE, ty: storage, count: None },
                ],
            });
            let layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("yuv420"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
            let pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("yuv420"),
                layout: Some(&layout),
                module: &module,
                entry_point: Some("yuv420"),
                compilation_options: Default::default(),
                cache: None,
            });
            YuvPipe {
                bgl,
                pipe,
                #[cfg(not(target_arch = "wasm32"))]
                surface: Default::default(),
                #[cfg(not(target_arch = "wasm32"))]
                admission: Default::default(),
                #[cfg(not(target_arch = "wasm32"))]
                composite: Default::default(),
                #[cfg(not(target_arch = "wasm32"))]
                materialize_tail: std::env::var_os("EFFECTCRAFT_GPU_MATERIALIZE_TAIL").is_some_and(|v| v == "1"),
                #[cfg(not(target_arch = "wasm32"))]
                bgra: std::env::var_os("EFFECTCRAFT_GPU_BGRA_FIRST").is_some_and(|v| v == "1").then(bgra::Control::default),
                master: Default::default(),
                movie8: Default::default(),
                pool: Arc::default(),
                traffic: Mutex::default(),
            }
        })
    }
}

/// Y, then U and V. Local compute consumers require whole invocations.
/// Movie readback only requires a whole number of u32 words per row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    w: u32,
    h: u32,
    /// Samples from one luma row to the next.
    stride: u32,
    /// Bytes of a sample.
    sample: u32,
}

impl Layout {
    /// `None`: an empty frame, or one whose buffer or dispatch is larger than `limits` allow.
    pub(crate) fn new(w: u32, h: u32, to: Yuv420, limits: &wgpu::Limits) -> Option<Layout> {
        let l = Layout { w, h, stride: w.checked_next_multiple_of(8)?, sample: if to.codes == Codes420::Ten { 2 } else { 1 } };
        // Bound the shader's word offsets and host row arithmetic before
        // computing plane sizes, including for untrusted public formats.
        let row = l.stride.checked_mul(l.sample)?;
        let size = u64::from(row).checked_mul(u64::from(h) + u64::from(h.div_ceil(2)))?;
        let (x, y) = l.groups();
        (w > 0
            && h > 0
            && size / 4 <= u64::from(u32::MAX)
            && size <= limits.max_storage_buffer_binding_size
            && size <= limits.max_buffer_size
            && x.max(y) <= limits.max_compute_workgroups_per_dimension)
            .then_some(l)
    }

    /// Workgroups of 8×8 invocations, each 8×2 pixels.
    fn groups(self) -> (u32, u32) {
        (self.w.div_ceil(64), self.h.div_ceil(16))
    }

    /// One chroma word per plane. Separate U and V span twice as many pixels as UV.
    fn composite_groups(self, semiplanar: bool) -> (u32, u32) {
        let columns = if semiplanar { 32 } else { 64 };
        (self.w.div_ceil(columns / self.sample), self.h.div_ceil(16))
    }

    fn movie(mut self) -> Self {
        // new() already verified the coarser eight-sample rounding.
        self.stride = self.w.next_multiple_of(4 / self.sample);
        self
    }

    fn strides(self) -> (u32, u32) {
        let y = self.stride * self.sample;
        (y, (y / 4).div_ceil(2) * 4)
    }

    /// Bytes of the luma plane, and of each chroma plane.
    fn planes(self) -> (u64, u64) {
        let (y, c) = self.strides();
        (u64::from(y) * u64::from(self.h), u64::from(c) * u64::from(self.h.div_ceil(2)))
    }

    pub(crate) fn size(self) -> u64 {
        let (y, c) = self.planes();
        y + 2 * c
    }

    /// Match start_for's compact rows and the reservation made by submit.
    /// Separate chroma rows also cover a fallback from a tight native surface.
    fn slots(self, target: Target, budget: u64) -> usize {
        let Some(bytes) = target.charge(self.movie().size()) else { return 0 };
        (budget.min(POOL_BYTES) / bytes).min(SLOTS as u64) as usize
    }

    /// The planes in `view` without their padding, copied once.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn read<T: bytemuck::Pod>(self, view: &[u8]) -> Result<Planes<T>, String> {
        self.read_counted(view, &mut 0)
    }

    fn read_counted<T: bytemuck::Pod>(self, view: &[u8], copied: &mut u64) -> Result<Planes<T>, String> {
        let (y, c) = self.planes();
        let (y, c) = (y as usize, c as usize);
        let (row, chroma) = self.strides();
        let mut plane = |from: usize, len: usize, w: u32, stride: usize, h: u32| {
            let bytes = from.checked_add(len).and_then(|to| view.get(from..to)).ok_or("short GPU readback")?;
            let samples = crate::readback::rows::<T>(bytes, (w * self.sample) as usize, stride, h as usize)?;
            *copied += std::mem::size_of_val(samples.as_slice()) as u64;
            Ok::<_, String>(samples)
        };
        let (cw, ch) = (self.w.div_ceil(2), self.h.div_ceil(2));
        Ok(Planes { y: plane(0, y, self.w, row as usize, self.h)?, u: plane(y, c, cw, chroma as usize, ch)?, v: plane(y + c, c, cw, chroma as usize, ch)? })
    }
}

pub(crate) fn movie_slots(device: &wgpu::Device, w: u32, h: u32, to: Yuv420, budget: u64) -> usize {
    Layout::new(w, h, to, &device.limits()).map_or(0, |layout| layout.slots(Target::movie(device), budget))
}

// Cover Auto's three frames. Count storage, optional staging, padding and the uniform.
// One extra movie picture shares the byte budget but adds no cache slot.
// Blocking here could wait for a frame that only this producer can finish.
const SLOTS: usize = 3;
const POOL_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Staged,
    Direct,
    #[cfg(not(target_arch = "wasm32"))]
    Surface,
    #[cfg(not(target_arch = "wasm32"))]
    StagedSurface,
    // Tight semiplanar storage that releases its map before delivery.
    #[cfg(not(target_arch = "wasm32"))]
    TemporarySurface {
        staged: bool,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Compute(u64),
}

impl Target {
    fn movie(device: &wgpu::Device) -> Self {
        if device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) { Self::Direct } else { Self::Staged }
    }

    fn staged(self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(self, Self::StagedSurface | Self::TemporarySurface { staged: true }) {
            return true;
        }
        self == Self::Staged
    }

    fn usage(self) -> wgpu::BufferUsages {
        use wgpu::BufferUsages as Usage;
        match self {
            Self::Staged => Usage::STORAGE | Usage::COPY_SRC,
            #[cfg(not(target_arch = "wasm32"))]
            Self::StagedSurface | Self::TemporarySurface { staged: true } => Self::Staged.usage(),
            Self::Direct => Usage::STORAGE | Usage::MAP_READ,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Surface | Self::TemporarySurface { staged: false } => Self::Direct.usage(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Compute(_) => Usage::STORAGE,
        }
    }

    fn charge(self, size: u64) -> Option<u64> {
        let extra = match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Compute(result) => result,
            _ if self.staged() => size,
            _ => 0,
        };
        size.checked_add(32)?.checked_add(extra)
    }
}

struct Output {
    storage: wgpu::Buffer,
    uniform: wgpu::Buffer,
    params: [u8; 32],
}

impl Output {
    fn uniform(device: &wgpu::Device, params: &[u8; 32]) -> wgpu::Buffer {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("yuv420 params"), contents: params, usage: wgpu::BufferUsages::UNIFORM })
    }
}

struct Buffers {
    packed: Option<damage::Packed>,
    output: Output,
    staging: Option<wgpu::Buffer>,
}

impl Buffers {
    fn mapped_buffer(&self) -> &wgpu::Buffer {
        self.staging.as_ref().unwrap_or(&self.output.storage)
    }

    fn bytes(&self) -> u64 {
        self.output.storage.size() + 32 + self.staging.as_ref().map_or(0, wgpu::Buffer::size)
    }

    fn prepare(device: &wgpu::Device, size: u64, params: [u8; 32], cached: Option<Self>, target: Target) -> Result<Self, String> {
        let cached = match cached {
            Some(b) if b.output.params == params => return Ok(b),
            // Retire the old uniform before allocating its replacement.
            other => other.map(|b| (b.output.storage, b.staging)),
        };
        crate::context::init_resource(device, "yuv420 buffers", || {
            let uniform = Output::uniform(device, &params);
            if let Some((storage, staging)) = cached {
                return Self { packed: None, output: Output { storage, uniform, params }, staging };
            }
            let storage = device.create_buffer(&wgpu::BufferDescriptor { label: Some("yuv420 out"), size, usage: target.usage(), mapped_at_creation: false });
            let staging = target.staged().then(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("yuv420 staging"),
                    size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            });
            Self { packed: None, output: Output { storage, uniform, params }, staging }
        })
    }
}

#[derive(Default)]
struct Pool {
    free: Vec<Buffers>,
    // A submitted reservation lives until both the pending picture and the queue
    // release it. A successful map proves completion even if the queue callback lags.
    busy: Vec<(Weak<()>, u64)>,
    overflow: Option<(Weak<()>, u64)>,
    generation: u64,
    retired: bool,
}

impl Pool {
    /// A lost device cannot supply another frame. Drop completed allocations
    /// and their damage history, but keep every live reader and queue charge.
    fn retire(owner: &Mutex<Self>) {
        let mut pool = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !pool.retired {
            pool.retired = true;
            pool.generation = pool.generation.wrapping_add(1);
            let idle = std::mem::take(&mut pool.free);
            drop(pool);
            // Buffer destruction can call back into the driver.
            drop(idle);
        }
    }

    /// Reserve space for one temporary readback and one overflow slot.
    #[cfg(not(target_arch = "wasm32"))]
    fn can_lease(&self, bytes: u64) -> bool {
        // The temporary-copy decision also calls this before reserve_for
        // prunes weak entries left by a failed or abandoned map.
        !self.retired && bytes <= POOL_BYTES / (SLOTS as u64 + 1) && self.busy.iter().filter(|(pin, _)| pin.strong_count() != 0).count() < SLOTS - 1
    }

    fn busy_bytes(&self) -> u64 {
        self.busy.iter().chain(&self.overflow).filter(|(pin, _)| pin.strong_count() != 0).map(|(_, bytes)| *bytes).sum()
    }

    fn bytes(&self) -> u64 {
        self.busy_bytes() + self.free.iter().map(Buffers::bytes).sum::<u64>()
    }
}

struct Slot {
    pool: Arc<Mutex<Pool>>,
    pin: Arc<()>,
    generation: u64,
    overflow: bool,
}

impl Slot {
    #[cfg(test)]
    fn reserve(owner: &Arc<Mutex<Pool>>, size: u64) -> Option<(Self, Option<Buffers>)> {
        Self::reserve_for(owner, size, Target::Staged, false)
    }

    // Charge the private consumer result until delivery, or staging for a host read.
    fn reserve_for(owner: &Arc<Mutex<Pool>>, size: u64, target: Target, allow_overflow: bool) -> Option<(Self, Option<Buffers>)> {
        let mut pool = owner.lock().ok()?;
        if pool.retired {
            return None;
        }
        pool.busy.retain(|(pin, _)| pin.strong_count() != 0);
        let bytes = target.charge(size)?;
        if bytes > POOL_BYTES - pool.busy_bytes() {
            return None;
        }
        // A completed encoder mapping can outlive this batch. Leave a
        // regular slot and the overflow available for planar fallback.
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(target, Target::Surface | Target::StagedSurface) && !pool.can_lease(bytes) {
            return None;
        }
        let overflow = pool.busy.len() >= SLOTS;
        if overflow && (!allow_overflow || pool.overflow.as_ref().is_some_and(|(pin, _)| pin.strong_count() != 0)) {
            return None;
        }
        let matches = |b: &Buffers| b.output.storage.usage() == target.usage() && b.output.storage.size() == size;
        let cached = pool.free.iter().position(matches).map(|i| pool.free.swap_remove(i));
        while (!overflow && pool.busy.len() + pool.free.len() >= SLOTS) || pool.bytes() + bytes > POOL_BYTES {
            pool.free.pop()?;
        }
        let pin = Arc::new(());
        let charge = (Arc::downgrade(&pin), bytes);
        if overflow {
            pool.overflow = Some(charge);
        } else {
            pool.busy.push(charge);
        }
        Some((Self { pool: Arc::clone(owner), pin, generation: pool.generation, overflow }, cached))
    }

    fn recycle(self, buffers: Buffers) -> bool {
        let Ok(mut pool) = self.pool.lock() else { return false };
        let mine = Arc::downgrade(&self.pin);
        if !self.overflow {
            pool.busy.retain(|(pin, _)| !pin.ptr_eq(&mine));
        }
        if pool.retired || pool.generation != self.generation {
            return false;
        }
        if self.overflow {
            // A cancellation can leave a vacancy between admission and
            // successful unmap. A queue-only pin still occupies its slot.
            pool.busy.retain(|(pin, _)| pin.strong_count() != 0);
            if pool.busy.len() + pool.free.len() >= SLOTS || !pool.overflow.as_ref().is_some_and(|(pin, _)| pin.ptr_eq(&mine)) {
                return false;
            }
            // Transfer this picture's charge to the regular cache once,
            // even if its own completion callback hasn't run yet.
            pool.overflow = None;
        }
        pool.free.push(buffers);
        true
    }
}

impl YuvPipe {
    pub(crate) fn bytes(&self) -> u64 {
        let bytes = self.pool.lock().map_or(0, |p| p.bytes());
        #[cfg(not(target_arch = "wasm32"))]
        let bytes = bytes + self.bgra.as_ref().map_or(0, bgra::Control::bytes);
        bytes
    }

    pub(crate) fn trim(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(control) = &self.bgra {
            control.trim();
        }
        if let Ok(mut pool) = self.pool.lock() {
            pool.generation = pool.generation.wrapping_add(1);
            pool.free.clear();
        }
    }
}

/// Covers early exits during submission, map failure and abandonment. Check
/// after the map drops because unmapping can itself retire the context.
struct ReadbackOwner<'a> {
    g: &'a crate::GpuContext,
    pipe: &'a YuvPipe,
}

impl Drop for ReadbackOwner<'_> {
    fn drop(&mut self) {
        if self.g.check_health().is_err() {
            Pool::retire(&self.pipe.pool);
        }
    }
}

/// A frame whose planes the device is making. Only finish can return buffers
/// to the pool, after the mapped view is gone and the map has been released.
pub(crate) struct Pending<'a> {
    path: Path,
    // Drop order matters on abandonment. Cancel/unmap before releasing the
    // buffers and reader credit. The queue holds its own completion pin.
    map: crate::context::QueuedMap,
    buffers: Buffers,
    slot: Slot,
    layout: Layout,
    owner: ReadbackOwner<'a>,
}

impl Pending<'_> {
    pub(crate) fn finish(self) -> Option<Frame420> {
        let l = self.layout;
        self.finish_with(|view, copied| {
            Ok(if l.sample == 2 { Frame420::Bits10(l.read_counted(view, copied)?) } else { Frame420::Bits8(l.read_counted(view, copied)?) })
        })
    }

    fn finish_with<T>(self, read: impl FnOnce(&[u8], &mut u64) -> Result<T, String>) -> Option<T> {
        let waiting = web_time::Instant::now();
        let result = self.owner.g.read_queued(self.map, |view| {
            let wait = waiting.elapsed();
            let mut copied = 0;
            let start = web_time::Instant::now();
            let output = read(view, &mut copied);
            self.owner.pipe.copied(self.path, copied, start.elapsed(), wait);
            output
        });
        let planes = result.map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 readback: {err}")).ok()?;
        self.owner.g.check_health().ok()?;
        self.slot.recycle(self.buffers);
        Some(planes)
    }
}

pub(crate) use effectcraft_render::Conversion420 as Conversion;

impl crate::Gpu {
    pub(crate) fn start_planes(&self, r: &Renderer, comp: ItemId, t: Tick, bg: [f32; 3], conversion: Conversion) -> Option<Pending420<'_>> {
        if matches!(conversion, Conversion::Main10) && !bg.into_iter().all(f32::is_finite) {
            return None;
        }
        self.ctx.check_health().ok()?;
        // The encoder expects the full frame dimensions, including both chroma planes.
        if r.opts.roi.is_some() || !self.ctx.can_readback() || self.ctx.deferred.is_some() {
            return None;
        }
        // Sizes the kernel can't take fall back before any GPU work, not after a render.
        let (w, h) = walk::frame_size(r, comp, t)?;
        let yp = self.ctx.yuv_pipe()?;
        // The encoder goes before the wait: its textures return to the pool for the next frame.
        let planes = {
            let mut e = Enc::new(&self.ctx);
            start(&mut e, yp, (w, h), bg, conversion, |e| {
                #[cfg(not(target_arch = "wasm32"))]
                if !e.g.software {
                    return surface::composite::planar(e, yp, r, comp, t, (w, h), conversion);
                }
                walk::render(e, r, comp, t).map(MovieInput::from)
            })?
        };
        Some(Pending420::new(move || {
            let planes = planes.finish()?;
            // A device fault seen while the frame recorded makes the planes untrustworthy.
            self.ctx.check_health().ok()?;
            Some(planes)
        }))
    }
}

fn parameters(layout: Layout, bg: [f32; 3], conversion: Conversion) -> [u8; 32] {
    let to = conversion.output();
    let (w, h) = (layout.w, layout.h);
    let mut params = [0u8; 32];
    // (the flags of `yuv.wgsl`)
    let codes = match to.codes {
        Codes420::Eight => 0,
        Codes420::Ten => 1,
        Codes420::EightMean => 2,
    };
    let flags = codes | (u32::from(to.dither) << 2) | (u32::from(matches!(conversion, Conversion::Main10)) << 3);
    for (i, v) in [w, h, layout.stride, flags].into_iter().enumerate() {
        params[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, v) in [bg[0], bg[1], bg[2], 1.0].into_iter().enumerate() {
        params[16 + i * 4..16 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    params
}

struct Dispatch {
    #[cfg(not(target_arch = "wasm32"))]
    bgra: Option<bgra::Pass>,
    extent: Layout,
    readers: usize,
}

fn record<'e>(
    e: &'e mut Enc<'_>,
    yp: &YuvPipe,
    img: &GpuImage,
    dispatch: Dispatch,
    output: &Output,
    pipeline: &wgpu::ComputePipeline,
    extra: Option<&Composite>,
) -> &'e mut wgpu::CommandEncoder {
    let g = e.g;
    let view = img.texture.create_view(&Default::default());
    let readers = dispatch.readers;
    #[cfg(not(target_arch = "wasm32"))]
    let readers = readers + usize::from(dispatch.bgra.is_some());
    let enc = e.record_conversion(img, readers);
    let source = &view;
    #[cfg(not(target_arch = "wasm32"))]
    let source = if let Some(pass) = &dispatch.bgra {
        pass.record(&g.device, enc, &output.uniform, source);
        &pass.view
    } else {
        source
    };
    let group = g.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("yuv420"),
        layout: &yp.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: output.uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(source) },
            wgpu::BindGroupEntry { binding: 2, resource: output.storage.as_entire_binding() },
        ],
    });
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("yuv420"), timestamp_writes: None });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        let (x, y) = if let Some(layer) = extra {
            pass.set_bind_group(1, &layer.group, &[]);
            dispatch.extent.composite_groups(layer.semiplanar)
        } else {
            dispatch.extent.groups()
        };
        pass.dispatch_workgroups(x, y, 1);
    }
    enc
}

#[cfg(test)]
fn start_image<'a>(e: &mut Enc<'a>, yp: &'a YuvPipe, img: &GpuImage, bg: [f32; 3], conversion: Conversion) -> Option<Pending<'a>> {
    start(e, yp, (img.width, img.height), bg, conversion, |_| Some(img.clone().into()))
}

/// Reserve before rendering so a full pool can decline without a wasted walk.
pub(crate) fn start<'a>(
    e: &mut Enc<'a>,
    yp: &'a YuvPipe,
    (w, h): (u32, u32),
    bg: [f32; 3],
    conversion: Conversion,
    render: impl FnOnce(&mut Enc<'a>) -> Option<MovieInput>,
) -> Option<Pending<'a>> {
    let target = Target::movie(&e.g.device);
    start_for(e, yp, (w, h), bg, conversion, Packing { target, pipeline: &yp.pipe, resize: None }, render)
}

struct Packing<'a> {
    target: Target,
    pipeline: &'a wgpu::ComputePipeline,
    resize: Option<SurfaceResize>,
}

fn start_for<'a, I: Into<MovieInput>>(
    e: &mut Enc<'a>,
    yp: &'a YuvPipe,
    (w, h): (u32, u32),
    bg: [f32; 3],
    conversion: Conversion,
    Packing { target, pipeline, resize }: Packing,
    render: impl FnOnce(&mut Enc<'a>) -> Option<I>,
) -> Option<Pending<'a>> {
    let g = e.g;
    if !g.can_wait() {
        return None;
    }
    let (ow, oh) = resize.map_or((w, h), |r| r.size);
    let layout = Layout::new(ow, oh, conversion.output(), &g.device.limits())?.movie();
    let (size, path) = match target {
        #[cfg(not(target_arch = "wasm32"))]
        Target::Surface | Target::StagedSurface | Target::TemporarySurface { .. } => {
            if resize.is_none() && layout.composite_groups(true).0 > g.device.limits().max_compute_workgroups_per_dimension {
                return None;
            }
            let path = if matches!(target, Target::TemporarySurface { .. }) { Path::TemporarySurface } else { Path::Surface };
            (layout.surface_bytes()?, path)
        }
        _ => (layout.size(), if resize.is_some() { Path::ResizedPlanar } else { Path::Planar }),
    };
    let pixels = u64::from(ow) * u64::from(oh);
    let cells = u64::from(ow.div_ceil(2)) * u64::from(oh.div_ceil(2));
    let taps = resize.map_or(1, |r| match r.quality {
        effectcraft_project::render_queue::ResizeQuality::Low => 4,
        effectcraft_project::render_queue::ResizeQuality::High => 16,
    });
    let kernel = MovieKernel {
        path,
        pipe: pipeline,
        patch: Some(damage::Footprint::Yuv420 {
            codes: conversion.output().codes,
            interleaved: !matches!(path, Path::Planar | Path::ResizedPlanar),
            filter: resize.map(|r| r.quality),
        }),
        input_size: (w, h),
        layout,
        params: parameters(layout, bg, conversion),
        size,
        active: (pixels + cells * 2) * u64::from(layout.sample),
        loads: taps * if conversion.output().codes == Codes420::EightMean { cells * 4 } else { pixels },
    };
    submit(e, yp, kernel, target, render)
}

pub(crate) struct MovieInput {
    canvas: GpuImage,
    composite: Option<Composite>,
}

struct Composite {
    // Keep the pooled matte live until the packing dispatch is recorded.
    _matte: Option<GpuImage>,
    semiplanar: bool,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    loads: u64,
    // Backdrop and matte stay RGBA32F even for a byte foreground.
    float_inputs: u64,
    bytes_per_load: u64,
}

impl Composite {
    fn read_bytes(&self) -> u64 {
        (self.loads - self.float_inputs) * self.bytes_per_load + self.float_inputs * 16
    }
}

impl From<GpuImage> for MovieInput {
    fn from(canvas: GpuImage) -> Self {
        Self { canvas, composite: None }
    }
}

struct MovieKernel<'a> {
    path: Path,
    // The footprint maps source damage into the output coordinate system.
    patch: Option<damage::Footprint>,
    input_size: (u32, u32),
    pipe: &'a wgpu::ComputePipeline,
    layout: Layout,
    params: [u8; 32],
    size: u64,
    active: u64,
    loads: u64,
}

fn submit<'a, I: Into<MovieInput>>(
    e: &mut Enc<'a>,
    yp: &'a YuvPipe,
    kernel: MovieKernel<'_>,
    target: Target,
    render: impl FnOnce(&mut Enc<'a>) -> Option<I>,
) -> Option<Pending<'a>> {
    let g = e.g;
    let owner = ReadbackOwner { g, pipe: yp };
    let MovieKernel { path, pipe, layout, params, size, active, loads, input_size, .. } = kernel;
    let (w, h) = (layout.w, layout.h);
    // Abandoned maps can leave the only fitting slot pinned until a poll.
    let (slot, cached) = Slot::reserve_for(&yp.pool, size, target, false).or_else(|| {
        g.poll_readbacks(wgpu::PollType::Poll).ok()?;
        Slot::reserve_for(&yp.pool, size, target, true)
    })?;
    let valid = |input: &MovieInput| {
        let img = &input.canvas;
        if (img.width, img.height) != input_size || !g.can_wait() {
            return false;
        }
        // Resize derives filter centres from textureDimensions, so padding
        // could leak stale edge pixels. Master crops check each logical load.
        if input_size == (w, h) || matches!(path, Path::Master422 | Path::Master444) {
            return true;
        }
        let extent = img.texture.size();
        (extent.width, extent.height) == input_size
    };
    let Some(MovieInput { canvas: img, composite }) = render(e).map(Into::into).filter(valid) else {
        // Only the canvas was exposed to render. No packing command, copy or
        // map can reference this reservation yet, so its old stamp is intact.
        if let Some(buffers) = cached
            && g.check_health().is_ok()
        {
            slot.recycle(buffers);
        }
        return None;
    };
    let reused = cached.is_some();
    let (pipe, extra, read_bytes) = match &composite {
        Some(c) => (&c.pipeline, Some(c), c.read_bytes()),
        None => (pipe, None, loads * 16),
    };
    // Only the native, unresized, byte NV12 path already rounds to RGB8.
    // Deep exports must retain sub-byte information all the way to P010.
    #[cfg(not(target_arch = "wasm32"))]
    let bgra = yp
        .bgra
        .as_ref()
        .filter(|_| matches!(path, Path::Surface | Path::TemporarySurface) && layout.sample == 1 && input_size == (w, h) && extra.is_none())
        .and_then(|control| {
            let pass = control.prepare(&g.device, (w, h));
            if pass.is_none() {
                log::warn!(target: "effectcraft_gpu", "BGRA control declined {w}x{h}, packing from the regular canvas");
            }
            pass
        });
    #[cfg(not(target_arch = "wasm32"))]
    let intermediate = if bgra.is_some() { u64::from(w) * u64::from(h) * 4 } else { 0 };
    #[cfg(target_arch = "wasm32")]
    let intermediate = 0;
    let read_bytes = read_bytes + intermediate;
    // Neither a fused layer nor a BGRA control can inherit a canvas-only stamp.
    let frame = if extra.is_none() && intermediate == 0 { crate::damage::Frame::for_canvas(e, &img) } else { None };
    let (packed, work) = damage::plan(frame, cached.as_ref(), &kernel);
    let mut staged = 0;
    let mut buffers = if let damage::Work::Hold = work {
        cached?
    } else {
        let (extent, params) = match &work {
            damage::Work::Patch(p) => (p.extent, p.params),
            _ => (layout, params),
        };
        let buffers =
            Buffers::prepare(&g.device, size, params, cached, target).map_err(|err| log::warn!(target: "effectcraft_gpu", "yuv420 buffers: {err}")).ok()?;
        let bands = work.bands(layout, target);
        let dispatch = Dispatch {
            #[cfg(not(target_arch = "wasm32"))]
            bgra,
            extent,
            readers: bands.as_ref().map_or(1, Vec::len),
        };
        let encoder = record(e, yp, &img, dispatch, &buffers.output, pipe, extra);
        if let Some(staging) = &buffers.staging {
            let all = [(0, size)];
            for &(start, len) in bands.as_deref().unwrap_or(&all) {
                encoder.copy_buffer_to_buffer(&buffers.output.storage, start, staging, start, len);
                staged += len;
            }
        }
        buffers
    };
    buffers.packed = packed;
    e.submit();
    g.check_health().ok()?;
    let pixels = u64::from(w) * u64::from(h);
    let (kind, reads) = match &work {
        damage::Work::Hold => ("hold", 0),
        damage::Work::Patch(p) => ("patch", p.loads * 16),
        damage::Work::Full => ("full", read_bytes),
    };
    match work {
        damage::Work::Hold => yp.held(path, pixels),
        damage::Work::Patch(p) => yp.submitted(path, p.writes, p.active, p.loads * 16, pixels, staged),
        damage::Work::Full => yp.submitted(path, size + intermediate, active + intermediate, read_bytes, pixels, staged),
    }
    // queue_map installs the queue pin independently of the map callback.
    // The reservation also stays live through the host reader's unmap.
    let map = g.queue_map(buffers.mapped_buffer(), Arc::clone(&slot.pin)).map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 map: {err}")).ok()?;
    g.transfers.count(false, size as usize);
    yp.map_requested(path, size);
    let done = g.work_done()?;
    *g.ahead.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
    log::trace!(target: "effectcraft_gpu", "packed readback {path:?} {w}x{h} from {input_size:?}, {kind} fused={} bgra_bytes={intermediate} reads={reads} map={size} staged={staged} reused={reused}", extra.is_some());
    Some(Pending { path, map, buffers, slot, layout, owner })
}

#[cfg(test)]
pub(crate) mod tests {
    use effectcraft_raster::Image;
    use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};

    use super::{Conversion, Layout};
    use crate::context::Enc;

    /// Every way an encoder takes its planes, below and above 8 bpc.
    pub(crate) fn ways() -> impl Iterator<Item = Yuv420> {
        [Codes420::Eight, Codes420::EightMean, Codes420::Ten].into_iter().flat_map(|codes| [false, true].map(|dither| Yuv420 { codes, dither }))
    }

    /// `img` converted on the device and read back.
    pub(crate) fn convert(g: &crate::Gpu, yp: &super::YuvPipe, img: &Image, bg: [f32; 3], to: Yuv420) -> Option<Frame420> {
        let src = g.ctx.upload_image(img).expect("upload");
        super::start_image(&mut Enc::new(&g.ctx), yp, &src, bg, Conversion::Rgb8(to))?.finish()
    }

    /// Premultiplied noise with some out-of-range values, opaque pixels, exact 8-bit levels and
    /// a few NaN and infinite components (the CPU writes 0 for NaN).
    pub(crate) fn noise(w: u32, h: u32, seed: u32) -> Image {
        let mut img = Image::new(w, h);
        let mut s = seed | 1;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s as f32 / u32::MAX as f32
        };
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = if i % 7 == 0 { 1.0 } else { rnd() };
            *p = if i % 97 == 3 {
                [f32::NAN, 0.5, f32::INFINITY, a]
            } else if i % 101 == 5 {
                [0.2, 0.3, 0.4, f32::NAN]
            } else if i % 103 == 7 {
                [f32::NEG_INFINITY, 0.1, 0.9, f32::INFINITY]
            } else if i % 5 == 0 {
                let q = (i % 256) as f32 / 255.0;
                [q, 1.0 - q, q * 0.5, 1.0]
            } else {
                [rnd() * a * 1.1 - 0.02, rnd() * a, rnd() * a, a]
            };
        }
        img
    }

    /// Check `got` against the CPU's `want`. Software adapters (llvmpipe, WARP) must match
    /// exactly. A hardware driver may contract multiply-adds or divide less exactly, which
    /// moves a value near a rounding boundary by one level (seen on an RTX 3090 under Vulkan):
    /// there every code must be within one level (four at 10 bits, where that is what one 8-bit
    /// step of a colour makes) and at most `budget` of them off (about 2–3× the rate measured on
    /// the 3090). A wrong formula, rounding mode or NaN rule fails either way on software adapters.
    pub(crate) fn assert_parity(g: &crate::Gpu, got: &Frame420, want: &Frame420, budget: f64, what: &str) {
        let codes = |f: &Frame420| -> (Vec<u16>, i32) {
            match f {
                Frame420::Bits8(p) => (p.y.iter().chain(&p.u).chain(&p.v).map(|&c| u16::from(c)).collect(), 1),
                Frame420::Bits10(p) => (p.y.iter().chain(&p.u).chain(&p.v).copied().collect(), 4),
            }
        };
        let ((got, step), (want, want_step)) = (codes(got), codes(want));
        assert_eq!((got.len(), step), (want.len(), want_step), "{what}: length and depth");
        let diff: Vec<usize> = (0..got.len()).filter(|&i| got[i] != want[i]).collect();
        let max = diff.iter().map(|&i| (i32::from(got[i]) - i32::from(want[i])).abs()).max().unwrap_or(0);
        eprintln!("{what} on {}: {} of {} codes differ (max {max})", g.ctx.name, diff.len(), got.len());
        if g.ctx.software {
            assert!(diff.is_empty(), "{what}: a software adapter must match exactly, first diffs at {:?}", &diff[..diff.len().min(10)]);
            return;
        }
        assert!(max <= step, "{what}: a code is {max} levels off, first diffs at {:?}", &diff[..diff.len().min(10)]);
        assert!(diff.len() as f64 <= budget * got.len() as f64, "{what}: {} of {} codes off", diff.len(), got.len());
    }

    /// Whole invocations, part of one, and frames whose last cells lack a column, a row or both.
    #[test]
    fn yuv420_matches_cpu() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).expect("yuv420 pipe");
        for (w, h, bg) in [
            (264u32, 150u32, [0.05, 0.1, 0.2]),
            (8, 2, [1.0, 1.0, 1.0]),
            (1928, 6, [0.0, 0.0, 0.0]),
            (1, 1, [0.3, 0.6, 0.9]),
            (2, 3, [0.0; 3]),
            (130, 34, [0.5; 3]),
            (257, 131, [0.2, 0.0, 0.7]),
        ] {
            let img = noise(w, h, w ^ (h << 16));
            for to in ways() {
                let got = convert(g, &yp, &img, bg, to).expect("readback");
                assert_parity(g, &got, &to.over(&img, bg), 0.00005, &format!("noise {w}x{h} {to:?}"));
            }
        }
    }

    /// The CPU P010 writer uses the same float conversion as export's deep Source.
    /// Compare after removing its six low padding bits and separating Cb and Cr.
    pub(super) fn assert_main10(g: &crate::Gpu, got: &Frame420, img: &Image, bg: [f32; 3]) {
        use effectcraft_raster::yuv::surface::{Colour, Format, Plane, Surface};
        let (w, h) = (img.width as usize, img.height as usize);
        let mut y = vec![0; 2 * w * h];
        let mut uv = vec![0; 4 * w.div_ceil(2) * h.div_ceil(2)];
        Surface {
            format: Format::P010Le,
            colour: Colour::BT709_LIMITED,
            width: img.width,
            height: img.height,
            y: Plane { bytes: &mut y, stride: 2 * w },
            uv: Plane { bytes: &mut uv, stride: 4 * w.div_ceil(2) },
        }
        .write_over(img, bg)
        .unwrap();
        assert!(got.fits(img.width, img.height));
        let Frame420::Bits10(p) = got else { panic!("Main10 lost depth") };
        let words = |bytes: &[u8]| u16::from_le_bytes([bytes[0], bytes[1]]) >> 6;
        let tolerance = u16::from(!g.ctx.software);
        for (name, plane, bytes, stride, max) in [("Y", &p.y, y.as_slice(), 2, 940), ("U", &p.u, uv.as_slice(), 4, 960), ("V", &p.v, &uv[2..], 4, 960)] {
            for (i, (&code, src)) in plane.iter().zip(bytes.chunks(stride)).enumerate() {
                let want = words(src);
                assert!((64..=max).contains(&code) && code.abs_diff(want) <= tolerance, "{name}[{i}] got {code}, expected {want}");
            }
        }
    }

    #[test]
    fn main10_preserves_sub_byte_greys_and_matches_float_chroma_at_edges() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let bg = [0.1, 0.3, 0.7];
        for (w, h) in [(2, 1), (9, 3), (257, 131), (264, 150)] {
            let mut img = noise(w, h, 75);
            img.data[0] = [0.500, 0.500, 0.500, 1.0];
            img.data[1] = [0.501, 0.501, 0.501, 1.0];
            let src = g.ctx.upload_image(&img).unwrap();
            let pack = |conversion| super::start_image(&mut Enc::new(&g.ctx), &yp, &src, bg, conversion).unwrap().finish().unwrap();
            // Reuse a slot of identical dimensions across both kinds of ten-bit input.
            let byte = Conversion::Rgb8(Codes420::Ten.into());
            let Frame420::Bits10(old) = pack(byte) else { panic!("expected ten-bit output") };
            assert_eq!(old.y[0], old.y[1]);
            let deep = pack(Conversion::Main10);
            assert_main10(g, &deep, &img, bg);
            let Frame420::Bits10(p) = deep else { panic!("expected ten-bit output") };
            assert!(p.y[0] < p.y[1]);
            assert_eq!(pack(byte), Frame420::Bits10(old));
        }
    }

    #[test]
    fn abandoned_planes_stay_charged_until_queue_completion() {
        let pool = std::sync::Arc::new(std::sync::Mutex::new(super::Pool::default()));
        let layout = Layout::new(7680, 4320, Codes420::Ten.into(), &wgpu::Limits::default()).unwrap();
        let reserve = || super::Slot::reserve(&pool, layout.size());
        let (slot, _) = reserve().unwrap();
        let queue_pin = slot.pin.clone();
        drop(slot);
        assert!(reserve().is_none(), "cancelling a map cannot release the queue's charge");
        drop(queue_pin);
        assert!(reserve().is_some());
    }

    #[test]
    fn overflow_cannot_escape_the_byte_cap_or_retire_on_map_cancellation() {
        use super::{POOL_BYTES, Pool, SLOTS, Slot, Target};
        let pool = std::sync::Arc::new(std::sync::Mutex::new(Pool::default()));
        let live: Vec<_> = (0..SLOTS).map(|_| Slot::reserve(&pool, 4096).unwrap().0).collect();
        let reserve = |size| Slot::reserve_for(&pool, size, Target::Direct, true);
        let room = POOL_BYTES - pool.lock().unwrap().bytes();
        assert!(reserve(room).is_none(), "parameters also need space");
        let (extra, _) = reserve(room - 32).unwrap();
        assert_eq!(pool.lock().unwrap().bytes(), POOL_BYTES);
        let fence = extra.pin.clone();
        drop(extra);
        assert!(reserve(4096).is_none());
        drop(fence);
        let (extra, _) = reserve(4096).unwrap();
        assert!(reserve(4096).is_none(), "one outstanding overflow even with spare bytes");
        drop(live);
        let (regular, _) = reserve(4096).unwrap();
        assert!(!regular.overflow && extra.overflow);
    }

    #[test]
    fn compact_rows_skip_padding_and_preserve_the_last_chroma_cell() {
        for to in ways() {
            let original = Layout::new(97, 61, to, &wgpu::Limits::default()).unwrap();
            let movie = original.movie();
            assert!(movie.size() < original.size());
            let unit = movie.sample as usize;
            let mut view = Vec::new();
            let mut expected = Vec::<Vec<u8>>::new();
            for (index, (width, height)) in [(97, 61), (49, 31), (49, 31)].into_iter().enumerate() {
                let mut plane = Vec::new();
                let row = width * unit;
                for y in 0..height {
                    let bytes = (0..row).map(|x| ((x + y + index) % 241) as u8);
                    plane.extend(bytes.clone());
                    view.extend(bytes);
                    view.resize(view.len().next_multiple_of(4), 255);
                }
                expected.push(plane);
            }
            assert_eq!(view.len() as u64, movie.size());
            let mut copied = 0;
            let planes = movie.read_counted::<u8>(&view, &mut copied).unwrap();
            assert_eq!([planes.y, planes.u, planes.v].as_slice(), expected.as_slice());
            assert!(copied < movie.size());
            assert!(movie.read_counted::<u8>(&view[..view.len() - 1], &mut 0).is_err());
        }
    }

    #[test]
    fn packed_frames_reuse_only_unmapped_planes_and_keep_overflow_packed() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let submit = |seed, to: Yuv420, bg| {
            let img = noise(97, 61, seed);
            let src = g.ctx.upload_image(&img).unwrap();
            let p = super::start_image(&mut Enc::new(&g.ctx), &yp, &src, bg, Conversion::Rgb8(to)).unwrap();
            (p, to.over(&img, bg))
        };
        let eight = Yuv420::from(Codes420::Eight);
        let mut live: Vec<_> = (0..super::SLOTS).map(|i| submit(2 * i as u32 + 1, eight, [0.0; 3])).collect();
        assert!(live.iter().all(|(p, _)| !p.slot.overflow));
        let (overflow, want) = submit(31, Codes420::Ten.into(), [0.3; 3]);
        assert!(overflow.slot.overflow);
        assert!(
            super::start(&mut Enc::new(&g.ctx), &yp, (97, 61), [0.0; 3], Conversion::Rgb8(eight), |_| { panic!("a rejected frame must not render") }).is_none()
        );
        assert_parity(g, &overflow.finish().unwrap(), &want, 0.0005, "one-shot packed read");

        // Finishing the last frame first also delivers the earlier callbacks. Their
        // mappings are still owned, even when the queue has finished writing them.
        let (last, want) = live.pop().unwrap();
        let staging = last.buffers.mapped_buffer().clone();
        let out = last.buffers.output.storage.clone();
        assert_parity(g, &last.finish().unwrap(), &want, 0.0005, "last");
        let (next, want) = submit(45, Yuv420 { codes: Codes420::EightMean, dither: true }, [0.1, 0.2, 0.3]);
        assert_eq!(*next.buffers.mapped_buffer(), staging);
        assert_eq!(next.buffers.output.storage, out);
        drop(live.pop().unwrap());
        yp.trim();
        assert_parity(g, &next.finish().unwrap(), &want, 0.0005, "new parameters");
        for (p, want) in live {
            assert_parity(g, &p.finish().unwrap(), &want, 0.0005, "earlier");
        }
        assert!(yp.pool.lock().unwrap().free.is_empty(), "trim invalidates outstanding returns");
    }

    #[test]
    fn completed_overflow_can_fill_only_a_released_regular_slot() {
        use super::{POOL_BYTES, SLOTS, Slot, Target};
        let Some(g) = crate::tests::gpu() else { return };
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let to = Conversion::Main10;
        let size = Layout::new(97, 61, to.output(), &g.ctx.device.limits()).unwrap().movie().size();
        let charge = Target::movie(&g.ctx.device).charge(size).unwrap();
        // Model large regular readers without allocating their backing stores.
        let regular = (POOL_BYTES - charge) / SLOTS as u64;
        for (queue_holds, trim) in [(true, false), (false, true), (false, false)] {
            let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
            let reserve = || Slot::reserve_for(&yp.pool, regular - 32, Target::Direct, false).unwrap().0;
            let mut live: Vec<_> = (0..SLOTS).map(|_| reserve()).collect();
            let submit = || super::start_image(&mut Enc::new(&g.ctx), &yp, &src, [0.0; 3], to).unwrap();
            let extra = submit();
            assert!(extra.slot.overflow);
            let mapped = extra.buffers.mapped_buffer().clone();
            let callback = extra.slot.pin.clone();
            let cancelled = live.pop().unwrap();
            let queue = queue_holds.then(|| cancelled.pin.clone());
            drop(cancelled);
            if trim {
                yp.trim();
            }
            let expected = extra.finish().unwrap();
            if queue.is_some() || trim {
                assert!(yp.pool.lock().unwrap().free.is_empty());
                let occupied = live.len() + usize::from(queue.is_some());
                assert_eq!(yp.bytes(), occupied as u64 * regular + charge, "outstanding callbacks retain their charges");
                continue;
            }
            let retained = live.len() as u64 * regular + charge;
            assert_eq!(yp.bytes(), retained);
            let retry = submit();
            assert!(!retry.slot.overflow);
            assert_eq!(retry.buffers.mapped_buffer(), &mapped);
            drop(callback);
            assert_eq!(yp.bytes(), retained);
            assert_eq!(retry.finish().unwrap(), expected);
        }
    }

    #[test]
    fn finishing_regular_readers_before_overflow_cannot_create_a_fourth_spare() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let submit = || super::start_image(&mut Enc::new(&g.ctx), &yp, &src, [0.0; 3], Conversion::Rgb8(Yuv420::default())).unwrap();
        let regular: Vec<_> = (0..super::SLOTS).map(|_| submit()).collect();
        let extra = submit();
        assert!(extra.slot.overflow);
        for frame in regular {
            frame.finish().unwrap();
        }
        let discarded = extra.buffers.mapped_buffer().clone();
        extra.finish().unwrap();
        let pool = yp.pool.lock().unwrap();
        assert_eq!(pool.free.len(), super::SLOTS);
        assert!(pool.free.iter().all(|b| b.mapped_buffer() != &discarded));
    }

    #[test]
    fn declined_render_returns_untouched_planes_unless_trimmed() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let wrong = g.ctx.upload_image(&noise(96, 61, 9)).unwrap();
        let to = Conversion::Main10;
        let submit = || super::start_image(&mut Enc::new(&g.ctx), &yp, &src, [0.0; 3], to).unwrap();
        let first = submit();
        let mapped = first.buffers.mapped_buffer().clone();
        let storage = first.buffers.output.storage.clone();
        let expected = first.finish().unwrap();
        let before = *yp.traffic.lock().unwrap();
        for input in [None, Some(wrong.into())] {
            assert!(super::start(&mut Enc::new(&g.ctx), &yp, (97, 61), [0.0; 3], to, |_| input).is_none());
        }
        assert_eq!(*yp.traffic.lock().unwrap(), before);
        let retry = submit();
        assert_eq!(retry.buffers.mapped_buffer(), &mapped);
        assert_eq!(retry.buffers.output.storage, storage);
        assert_eq!(retry.finish().unwrap(), expected);

        let declined = super::start(&mut Enc::new(&g.ctx), &yp, (97, 61), [0.0; 3], to, |_| {
            yp.trim();
            None
        });
        assert!(declined.is_none());
        assert_eq!(yp.bytes(), 0);
    }

    #[test]
    fn rejected_mapped_rows_discard_only_their_own_buffers_and_count_the_copy() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let submit = || super::start_image(&mut Enc::new(&g.ctx), &yp, &src, [0.0; 3], Conversion::Rgb8(Yuv420::default())).unwrap();
        let other = submit();
        let bad = submit();
        let rejected = bad.buffers.mapped_buffer().clone();
        let layout = bad.layout;
        let result = bad.finish_with(|view, copied| {
            // Simulate a short final plane after Y and U were copied.
            layout.read_counted::<u8>(&view[..view.len() - 1], copied)
        });
        assert!(result.is_none());
        let traffic = *yp.traffic.lock().unwrap();
        assert!(traffic.host_reads > 0 && traffic.host_reads < layout.size());
        assert_eq!(traffic.host_reads, traffic.host_writes);
        assert_eq!(traffic.planar.host_payload, traffic.host_reads);
        assert!(yp.pool.lock().unwrap().free.is_empty());
        let expected = other.finish().unwrap();
        let next = submit();
        assert_ne!(next.buffers.mapped_buffer(), &rejected);
        assert_eq!(next.finish().unwrap(), expected);
    }

    #[test]
    fn loss_before_consumption_discards_packed_frames() {
        let Some(_) = crate::tests::gpu() else { return };
        let g = crate::Gpu::try_headless().unwrap();
        let yp = g.ctx.yuv_pipe().unwrap();
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let submit = || super::start_image(&mut Enc::new(&g.ctx), yp, &src, [0.0; 3], Conversion::Rgb8(Yuv420::default()));
        // Leave an unrelated completed allocation in the cache. The failed
        // eight-bit frame must invalidate that history as well as its own.
        super::start_image(&mut Enc::new(&g.ctx), yp, &src, [0.0; 3], Conversion::Main10).unwrap().finish().unwrap();
        let before = g.ctx.packed_movie_traffic();
        let pending = submit().unwrap();
        assert!(!yp.pool.lock().unwrap().free.is_empty());
        g.ctx.device_failure_notifier()("lost during packed readback".into());
        assert!(pending.finish().is_none());
        assert!(yp.pool.lock().unwrap().free.is_empty());
        let after = g.ctx.packed_movie_traffic();
        assert!(after.map_bytes > before.map_bytes && after.storage_writes > before.storage_writes);
        assert_eq!((after.acquired_views, after.host_reads, after.host_writes), (before.acquired_views, before.host_reads, before.host_writes));
        assert!(submit().is_none());
        assert!(g.ctx.check_health().unwrap_err().contains("lost during packed readback"));
    }

    #[test]
    fn plane_slots_include_both_padded_buffers_and_shrink_at_8k() {
        use super::Target::Staged;
        let ten = Yuv420::from(Codes420::Ten);
        let layout = |w, h| Layout::new(w, h, ten, &wgpu::Limits::default()).unwrap();
        let odd = layout(65, 33);
        let pair = 2 * odd.movie().size() + 32;
        assert!(odd.slots(Staged, pair * 2 - 1) < odd.slots(Staged, pair * 2));
        let uhd = layout(3840, 2160);
        let large = layout(7680, 4320);
        assert!(uhd.slots(Staged, u64::MAX) > large.slots(Staged, u64::MAX));
        assert!(large.slots(Staged, u64::MAX) > 0);
        assert!(large.slots(Staged, u64::MAX) as u64 * (2 * large.size() + 32) <= super::POOL_BYTES);
    }

    #[test]
    fn movie_window_matches_reserved_bytes_for_direct_and_staged_planes() {
        use super::{Pool, Slot, Target};
        for (w, h) in [(97, 61), (3840, 2160), (7680, 4320)] {
            for to in ways() {
                let layout = Layout::new(w, h, to, &wgpu::Limits::default()).unwrap();
                for target in [Target::Direct, Target::Staged] {
                    let pool = std::sync::Arc::new(std::sync::Mutex::new(Pool::default()));
                    let mut live = Vec::new();
                    while let Some((slot, _)) = Slot::reserve_for(&pool, layout.movie().size(), target, false) {
                        live.push(slot);
                        let used = pool.lock().unwrap().bytes();
                        assert_eq!(layout.slots(target, used), live.len());
                        assert!(layout.slots(target, used - 1) < live.len());
                    }
                    assert_eq!(layout.slots(target, u64::MAX), live.len());
                }
            }
        }
    }

    #[test]
    fn yuv420_ring_reuses_only_finished_slots_and_survives_cancellation() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let bg = [0.25, 0.5, 0.0];
        for to in [Yuv420::from(Codes420::Eight), Yuv420::from(Codes420::Ten)] {
            let layout = Layout::new(97, 61, to, &g.ctx.device.limits()).unwrap();
            let submit = |seed| {
                let img = noise(97, 61, seed);
                let src = g.ctx.upload_image(&img).unwrap();
                let p = super::start_image(&mut Enc::new(&g.ctx), &yp, &src, bg, Conversion::Rgb8(to)).unwrap();
                (p, to.over(&img, bg))
            };
            let mut pending = std::collections::VecDeque::new();
            for i in 0..super::movie_slots(&g.ctx.device, 97, 61, to, u64::MAX) {
                pending.push_back(submit(2 * i as u32 + 1));
            }
            assert!(super::Slot::reserve(&yp.pool, layout.size()).is_none(), "busy staging buffers cannot be overwritten");
            let (first, want) = pending.pop_front().unwrap();
            let first_buffer = first.buffers.mapped_buffer().clone();
            assert_parity(g, &first.finish().unwrap(), &want, 0.0005, "oldest");
            let (next, want) = submit(49);
            assert_eq!(*next.buffers.mapped_buffer(), first_buffer);
            pending.push_back((next, want));
            drop(pending.pop_front().unwrap());
            pending.push_back(submit(51));
            yp.trim();
            for (p, want) in pending {
                assert_parity(g, &p.finish().unwrap(), &want, 0.0005, "after wrap");
            }
            assert_eq!(yp.bytes(), 0, "trimmed slots must not repopulate the pool");
            assert!(g.ctx.check_health().is_ok());
        }
    }

    #[test]
    fn sizes_exceeding_buffer_limits_are_declined() {
        let def = wgpu::Limits::default();
        let (eight, ten) = (Yuv420::from(Codes420::Eight), Yuv420::from(Codes420::Ten));
        assert!(Layout::new(3840, 2160, eight, &def).is_some() && Layout::new(3840, 2160, ten, &def).is_some());
        // 16384×16384 planes are 384 MiB, over default max_storage_buffer_binding_size (128 MiB)
        // and max_buffer_size (256 MiB).
        assert!(Layout::new(16384, 16384, eight, &def).is_none());
        for to in [eight, ten] {
            let size = Layout::new(64, 64, to, &def).expect("a small frame").size();
            for (binding, buffer) in [(size, size), (size - 1, size), (size, size - 1)] {
                let limits = wgpu::Limits { max_storage_buffer_binding_size: binding, max_buffer_size: buffer, ..def.clone() };
                assert_eq!(Layout::new(64, 64, to, &limits).is_some(), binding == size && buffer == size);
            }
        }
        // 1x257 pixels are 17 groups high.
        assert!(Layout::new(1, 257, eight, &wgpu::Limits { max_compute_workgroups_per_dimension: 16, ..def.clone() }).is_none());

        let Some(_) = crate::tests::gpu() else { return };
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("adapter");
        let required_limits = wgpu::Limits { max_storage_buffer_binding_size: 4096, max_buffer_size: 4096, ..def };
        let (device, queue) = pollster::block_on(adapter.request_device(&crate::context::device_descriptor(required_limits))).expect("limited device");
        let g = crate::Gpu::new(&adapter, device, queue).expect("limited Gpu");
        let yp = super::YuvPipe::new(&g.ctx.device).expect("yuv420 pipe");
        assert!(convert(&g, &yp, &noise(64, 64, 1), [0.0; 3], eight).is_none());
        assert!(g.ctx.check_health().is_ok());
    }
}

#[cfg(test)]
mod accel_tests {
    use effectcraft_color::Label;
    use effectcraft_project::{BitDepth, Comp, ItemKind};
    use effectcraft_render::{Accelerator, Backend, RenderOpts, Renderer};
    use effectcraft_time::{FrameRate, Tick};

    use crate::tests::{Pattern, Scene, opts};

    fn scene(w: u32, h: u32) -> Scene {
        let mut s = Scene::new(BitDepth::Bpc8);
        let comp = Comp::new(w, h, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        s.cid = s.p.add_item("Comp yuv", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
        s.comp = comp;
        let l = s.footage(w + 7, h + 3);
        s.push(l);
        let sol = s.solid([0.9, 0.2, 0.4], w / 2, h / 3);
        s.push(sol);
        s
    }

    /// The accelerator's YUV frame is the export's CPU conversion of the very frame
    /// `comp_frame` returns, also when the next frame is recorded before it is waited for; and
    /// reads back only the planes.
    #[test]
    fn comp_frame_yuv420_is_the_cpu_conversion_of_comp_frame() {
        let Some(g) = crate::tests::gpu() else { return };
        for (w, h) in [(96, 60), (97, 61)] {
            let mut s = scene(w, h);
            // (the frames differ, so one that took the other's textures shows)
            s.p.comp_mut(s.cid).expect("the comp").layers[0].in_point = Tick::from_seconds_f64(1.0);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let bg = [0.2, 0.3, 0.4];
            let times = [Tick::ZERO, Tick::from_seconds_f64(1.5)];
            let initial = g.context().transfer_stats();
            let rgba = times.map(|t| g.comp_frame(&r, s.cid, t).expect("rgba frame"));
            let floats = g.context().transfer_stats();
            let active = 2 * u64::from(w * h) * 16;
            assert_eq!(floats.frame_payload - initial.frame_payload, active);
            assert!(floats.float_payload - initial.float_payload >= active);
            assert!(floats.float_map_bytes - initial.float_map_bytes >= floats.float_payload - initial.float_payload);
            assert!(rgba[0] != rgba[1]);
            for to in super::tests::ways() {
                let before = g.context().transfer_stats();
                let pending = times.map(|t| g.comp_frame_yuv420(&r, s.cid, t, bg, to).expect("started frame"));
                for (p, rgba) in pending.into_iter().zip(&rgba) {
                    let planes = p.finish().expect("yuv frame");
                    super::tests::assert_parity(g, &planes, &to.over(rgba, bg), 0.006, &format!("comp frame {w}x{h} {to:?}"));
                }
                let after = g.context().transfer_stats();
                assert_eq!(after.readbacks - before.readbacks, 2);
                assert_eq!(after.frame_payload, before.frame_payload);
                assert!((after.readback_bytes - before.readback_bytes) * 4 < 2 * u64::from(w * h) * 16, "the planes alone come back");
            }
        }
    }

    #[test]
    fn main10_reads_only_planes_from_a_deep_composition() {
        let Some(g) = crate::tests::gpu() else { return };
        let mut s = scene(97, 61);
        s.p.settings.bit_depth = BitDepth::Bpc32;
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(g);
        let bg = [0.3, 0.7, 0.1];
        let img = g.comp_frame(&r, s.cid, Tick::ZERO).unwrap();
        let before = g.context().transfer_stats();
        let got = g.comp_frame_main10(&r, s.cid, Tick::ZERO, bg).unwrap().finish().unwrap();
        let after = g.context().transfer_stats();
        super::tests::assert_main10(g, &got, &img, bg);
        assert_eq!(after.readbacks - before.readbacks, 1);
        assert!(after.readback_bytes - before.readback_bytes < u64::from(img.width * img.height) * 4);
    }

    #[test]
    fn movie_readback_tracks_submitted_and_consumed_bytes_on_both_routes() {
        let Some(g) = crate::tests::gpu() else { return };
        fn exercise(g: &crate::Gpu) {
            let mut s = scene(97, 61);
            s.p.settings.bit_depth = BitDepth::Bpc32;
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(g);
            let bg = [0.2, 0.3, 0.4];
            let img = g.comp_frame(&r, s.cid, Tick::ZERO).unwrap();
            let submit = || g.comp_frame_main10(&r, s.cid, Tick::ZERO, bg).unwrap();
            let before = g.context().packed_movie_traffic();
            drop(submit());
            let cancelled = g.context().packed_movie_traffic();
            assert!(cancelled.map_bytes > before.map_bytes);
            assert!(cancelled.map_requests > before.map_requests);
            assert_eq!(cancelled.acquired_views, before.acquired_views);
            assert_eq!(cancelled.host_reads, before.host_reads);
            assert_eq!(cancelled.planar.host_payload, before.planar.host_payload);
            assert_eq!(cancelled.planar.map_bytes - before.planar.map_bytes, cancelled.map_bytes - before.map_bytes);
            let frame = submit().finish().unwrap();
            super::tests::assert_main10(g, &frame, &img, bg);
            let after = g.context().packed_movie_traffic();
            let mapped = after.map_bytes - cancelled.map_bytes;
            let active = 2 * (97 * 61 + 2 * 49 * 31);
            assert_eq!(after.host_reads - cancelled.host_reads, active);
            assert_eq!(after.host_writes - cancelled.host_writes, active);
            assert_eq!(after.storage_writes - cancelled.storage_writes, mapped);
            assert_eq!(mapped - active, after.padding - cancelled.padding);
            assert_eq!(after.texture_reads - cancelled.texture_reads, 16 * 97 * 61);
            let direct = g.device().features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
            let staged = if direct { 0 } else { mapped };
            assert_eq!(after.staging_reads - cancelled.staging_reads, staged);
            assert_eq!(after.staging_writes - cancelled.staging_writes, staged);
            eprintln!("Main10 readback direct={direct} mapped={mapped} active={active} staged={staged}");
        }
        exercise(g);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("adapter");
        let feature = wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        if adapter.features().contains(feature) {
            let mut descriptor = crate::context::device_descriptor(wgpu::Limits::default());
            descriptor.required_features = feature;
            let (device, queue) = pollster::block_on(adapter.request_device(&descriptor)).unwrap();
            // Match headless exports. Shared-device startup also compiles unrelated 3D
            // pipelines, which can time out on software adapters before the first map.
            let ctx = crate::GpuContext::compositor(&adapter, device, queue).unwrap();
            exercise(&crate::Gpu::from_context(ctx));
        } else {
            eprintln!("Skipping direct readback because the adapter lacks MAPPABLE_PRIMARY_BUFFERS");
        }
    }

    /// The bounds below are in half-bytes per pixel. One float readback breaks them.
    #[test]
    fn packed_exports_read_back_only_their_planes() {
        use effectcraft_export::render_queue::{Channels, CodecProfile, OutputFormat, OutputModule, RenderSettings, TimeSpan, WebmVideoCodec};
        let Some(g) = crate::tests::gpu() else { return };
        let (w, h, frames) = (128, 64, 20);
        let mut s = scene(w, h);
        let rate = FrameRate::FPS_30;
        let comp = s.p.comp_mut(s.cid).expect("the comp");
        comp.duration = rate.tick_of(frames);
        // Pictures that change during and after the first batch.
        comp.layers[0].in_point = rate.tick_of(3);
        comp.layers[1].in_point = rate.tick_of(18);
        s.p.settings.gpu_acceleration = true;
        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        for (format, profile, bytes) in [
            (OutputFormat::H264, CodecProfile::Main, 3),
            (OutputFormat::Hevc, CodecProfile::Main, 3),
            (OutputFormat::Hevc, CodecProfile::Main10, 6),
            (OutputFormat::WebM, CodecProfile::Main, 5),
            (OutputFormat::Uncompressed, CodecProfile::Main, 8),
            (OutputFormat::ProRes, CodecProfile::Main, 8),
        ] {
            let mut output = OutputModule::for_format(format);
            output.codec.profile = profile;
            if format == OutputFormat::WebM {
                output.webm_codec = WebmVideoCodec::Vp9;
                output.channels = Channels::Rgba;
            }
            let renderer = std::sync::Mutex::new(Some(Backend::Gpu));
            let job = effectcraft_export::Job {
                project: &s.p,
                footage: &Pattern,
                expr: None,
                accel: Some(g),
                comp: s.cid,
                settings: &settings,
                output: &output,
                path: "/out/packed.mp4",
                sink: Some(&|_, _| ()),
                nested_switches: true,
                options: effectcraft_export::JobOptions { renderer: Some(&renderer), ..Default::default() },
            };
            let before = g.context().transfer_stats();
            effectcraft_export::export(&job, &mut |_| true).expect("export");
            let after = g.context().transfer_stats();
            let (pictures, read) = (after.readbacks - before.readbacks, after.readback_bytes - before.readback_bytes);
            assert!((1..=frames as u64).contains(&pictures), "{format:?} {profile:?}: {pictures} readbacks");
            assert!(2 * read <= bytes * pictures * u64::from(w * h), "{format:?} {profile:?}: {read} bytes in {pictures} readbacks");
        }
    }

    #[test]
    fn comp_frame_yuv420_falls_back_when_pipeline_init_failed() {
        let Some(_) = crate::tests::gpu() else { return };
        let g = crate::Gpu::try_headless().expect("headless Gpu");
        let _ = g.ctx.yuv.set(Err("simulated yuv420 init failure".into()));
        let s = scene(96, 60);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(&g);
        assert!(g.comp_frame_yuv420(&r, s.cid, Tick::ZERO, [0.0; 3], Default::default()).is_none());
        assert!(g.comp_frame_main10(&r, s.cid, Tick::ZERO, [0.0; 3]).is_none());
    }
}

#[cfg(test)]
mod tie_tests {
    use effectcraft_raster::Image;

    fn lum(r: u8, g: u8, b: u8) -> f32 {
        let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn px(p: [u8; 3]) -> [f32; 4] {
        [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, 1.0]
    }

    /// Opaque pixels whose Y (or whose 2×2 block's U or V) lands exactly on .5 in the CPU's f32
    /// math: a kernel that rounds ties the other way moves most of them.
    #[test]
    fn rounding_ties_match_cpu() {
        let mut ties: Vec<[u8; 3]> = vec![];
        for r in 0..=255u8 {
            for g in 0..=255u8 {
                for b in 0..=255u8 {
                    let x = 16.0 + 219.0 * lum(r, g, b);
                    if x - x.floor() == 0.5 {
                        ties.push([r, g, b]);
                    }
                }
            }
        }
        assert!(!ties.is_empty());
        let mut blocks: Vec<[[u8; 3]; 4]> = vec![];
        let mut s = 12345u32;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 24) as u8
        };
        // Bounded so the search stays quick in debug builds (a few hundred blocks).
        for _ in 0..8_000_000 {
            let blk = [[rnd(), rnd(), rnd()], [rnd(), rnd(), rnd()], [rnd(), rnd(), rnd()], [rnd(), rnd(), rnd()]];
            let (mut a0, mut a1) = (0f32, 0f32);
            for p in blk {
                let l = lum(p[0], p[1], p[2]);
                a0 += (p[2] as f32 / 255.0 - l) / 1.8556;
                a1 += (p[0] as f32 / 255.0 - l) / 1.5748;
            }
            let u = 128.0 + 224.0 * a0 / 4.0;
            let v = 128.0 + 224.0 * a1 / 4.0;
            if u - u.floor() == 0.5 || v - v.floor() == 0.5 {
                blocks.push(blk);
            }
        }
        eprintln!("Y tie pixels: {}, chroma tie blocks: {}", ties.len(), blocks.len());
        assert!(!blocks.is_empty());
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).expect("yuv420 pipe");
        let check = |img: &Image, budget: f64, what: &str| {
            for to in super::tests::ways() {
                let got = super::tests::convert(g, &yp, img, [0.0; 3], to).expect("readback");
                super::tests::assert_parity(g, &got, &to.over(img, [0.0; 3]), budget, &format!("{what} {to:?}"));
            }
        };
        let w = 1024usize;
        let h = (ties.len().div_ceil(w) + 1) & !1;
        let mut img = Image::new(w as u32, h as u32);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = px(ties[i % ties.len()]);
        }
        check(&img, 0.02, "Y ties");
        let cw = 512usize;
        let rows = blocks.len().div_ceil(cw);
        let mut img = Image::new((cw * 2) as u32, (rows * 2) as u32);
        for cy in 0..rows {
            for cx in 0..cw {
                let b = blocks[(cy * cw + cx) % blocks.len()];
                for (k, p) in b.iter().enumerate() {
                    let (x, y) = (cx * 2 + k % 2, cy * 2 + k / 2);
                    img.data[y * cw * 2 + x] = px(*p);
                }
            }
        }
        check(&img, 0.06, "chroma ties");
    }
}
