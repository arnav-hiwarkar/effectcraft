//! Export frames converted on the device to the encoder's 4:2:0 planes ([`Yuv420`], see
//! `shaders/yuv.wgsl`): a 4K frame reads back 12 MB of planes (25 MB at 10 bits) instead of
//! 133 MB of RGBA f32, and the CPU skips packing it to RGBA8 and converting that.

use std::sync::{Arc, Mutex, Weak};

use effectcraft_project::ItemId;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use effectcraft_render::{Pending420, Renderer};
use effectcraft_time::Tick;
use wgpu::util::DeviceExt;

use crate::context::{Enc, GpuImage};
use crate::walk;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod lease;

pub(crate) struct YuvPipe {
    bgl: wgpu::BindGroupLayout,
    pipe: wgpu::ComputePipeline,
    pool: Mutex<Pool>,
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
            YuvPipe { bgl, pipe, pool: Mutex::default() }
        })
    }
}

/// Where the planes of a frame are in the kernel's buffer: Y, then U and V, each row padded to
/// whole invocations (8 luma samples).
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
        let size = l.size();
        let (x, y) = l.groups();
        (w > 0
            && h > 0
            && size <= limits.max_storage_buffer_binding_size
            && size <= limits.max_buffer_size
            && x.max(y) <= limits.max_compute_workgroups_per_dimension)
            .then_some(l)
    }

    /// Workgroups of 8×8 invocations, each 8×2 pixels.
    fn groups(self) -> (u32, u32) {
        (self.w.div_ceil(64), self.h.div_ceil(16))
    }

    /// Bytes of the luma plane, and of each chroma plane.
    fn planes(self) -> (u64, u64) {
        let row = u64::from(self.stride) * u64::from(self.sample);
        (row * u64::from(self.h), row / 2 * u64::from(self.h.div_ceil(2)))
    }

    pub(crate) fn size(self) -> u64 {
        let (y, c) = self.planes();
        y + 2 * c
    }

    /// Storage, staging and the per-slot conversion parameters must all fit.
    pub(crate) fn slots(self, budget: u64) -> usize {
        let bytes = self.size().saturating_mul(2).saturating_add(32);
        (budget.min(POOL_BYTES) / bytes).min(SLOTS as u64) as usize
    }

    /// The planes in `view` without their padding, copied once.
    fn read<T: bytemuck::Pod>(self, view: &[u8]) -> Result<Planes<T>, String> {
        let (y, c) = self.planes();
        let (y, c) = (y as usize, c as usize);
        let row = (self.stride * self.sample) as usize;
        let plane = |from: usize, len: usize, w: u32, stride: usize, h: u32| {
            let bytes = from.checked_add(len).and_then(|to| view.get(from..to)).ok_or("short GPU readback")?;
            crate::readback::rows::<T>(bytes, (w * self.sample) as usize, stride, h as usize)
        };
        let (cw, ch) = (self.w.div_ceil(2), self.h.div_ceil(2));
        Ok(Planes { y: plane(0, y, self.w, row, self.h)?, u: plane(y, c, cw, row / 2, ch)?, v: plane(y + c, c, cw, row / 2, ch)? })
    }
}

// Cover Auto's three frames. Count both buffers, including padding, and the uniform.
// Larger/manual batches keep the original one-shot packed route on overflow. Blocking
// here could wait for a frame that only this producer can finish.
const SLOTS: usize = 3;
const POOL_BYTES: u64 = 256 << 20;

struct Output {
    storage: wgpu::Buffer,
    uniform: wgpu::Buffer,
    params: [u8; 32],
}

struct Buffers {
    output: Output,
    staging: Option<wgpu::Buffer>,
}

impl Buffers {
    fn bytes(&self) -> u64 {
        self.output.storage.size() + 32 + self.staging.as_ref().map_or(0, wgpu::Buffer::size)
    }

    fn prepare(device: &wgpu::Device, size: u64, params: [u8; 32], cached: Option<Self>, readback: bool) -> Result<Self, String> {
        let cached = match cached {
            Some(b) if b.output.params == params => return Ok(b),
            other => other,
        };
        crate::context::init_resource(device, "yuv420 buffers", || {
            let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("yuv420 params"),
                contents: &params,
                usage: wgpu::BufferUsages::UNIFORM,
            });
            if let Some(b) = cached {
                return Self { output: Output { uniform, params, ..b.output }, staging: b.staging };
            }
            let storage = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("yuv420 out"),
                size,
                usage: if readback { wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC } else { wgpu::BufferUsages::STORAGE },
                mapped_at_creation: false,
            });
            let staging = readback.then(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("yuv420 staging"),
                    size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            });
            Self { output: Output { storage, uniform, params }, staging }
        })
    }
}

#[derive(Default)]
struct Pool {
    free: Vec<Buffers>,
    // A submitted reservation lives until both the pending picture and the queue
    // release it. A successful map proves completion even if the queue callback lags.
    busy: Vec<(Weak<()>, u64)>,
    generation: u64,
}

impl Pool {
    fn busy_bytes(&self) -> u64 {
        self.busy.iter().filter(|(pin, _)| pin.strong_count() != 0).map(|(_, bytes)| *bytes).sum()
    }

    fn bytes(&self) -> u64 {
        self.busy_bytes() + self.free.iter().map(Buffers::bytes).sum::<u64>()
    }
}

struct Slot<'a> {
    pool: &'a Mutex<Pool>,
    pin: Arc<()>,
    generation: u64,
}

impl<'a> Slot<'a> {
    fn reserve(owner: &'a Mutex<Pool>, size: u64) -> Option<(Self, Option<Buffers>)> {
        Self::reserve_for(owner, size, None)
    }

    // Charge the private consumer result until delivery, or staging for a host read.
    fn reserve_for(owner: &'a Mutex<Pool>, size: u64, result_bytes: Option<u64>) -> Option<(Self, Option<Buffers>)> {
        let mut pool = owner.lock().ok()?;
        pool.busy.retain(|(pin, _)| pin.strong_count() != 0);
        let bytes = size.checked_add(32)?.checked_add(result_bytes.unwrap_or(size))?;
        if pool.busy.len() >= SLOTS || bytes > POOL_BYTES - pool.busy_bytes() {
            return None;
        }
        let matches = |b: &Buffers| b.staging.is_none() == result_bytes.is_some() && b.output.storage.size() == size;
        let cached = pool.free.iter().position(matches).map(|i| pool.free.swap_remove(i));
        while pool.busy.len() + pool.free.len() >= SLOTS || pool.bytes() + bytes > POOL_BYTES {
            pool.free.pop()?;
        }
        let pin = Arc::new(());
        pool.busy.push((Arc::downgrade(&pin), bytes));
        Some((Self { pool: owner, pin, generation: pool.generation }, cached))
    }

    fn recycle(self, buffers: Buffers) -> bool {
        if let Ok(mut pool) = self.pool.lock() {
            let mine = Arc::downgrade(&self.pin);
            pool.busy.retain(|(pin, _)| !pin.ptr_eq(&mine));
            if pool.generation == self.generation {
                pool.free.push(buffers);
                return true;
            }
        }
        false
    }
}

impl YuvPipe {
    pub(crate) fn bytes(&self) -> u64 {
        self.pool.lock().map_or(0, |p| p.bytes())
    }

    pub(crate) fn trim(&self) {
        if let Ok(mut pool) = self.pool.lock() {
            pool.generation = pool.generation.wrapping_add(1);
            pool.free.clear();
        }
    }
}

/// A frame whose planes the device is making. Only finish can return buffers
/// to the pool, after the mapped view is gone and the map has been released.
pub(crate) struct Pending<'a> {
    g: &'a crate::GpuContext,
    staging: wgpu::Buffer,
    queued: Option<(crate::context::QueuedMap, Slot<'a>, Output)>,
    layout: Layout,
}

impl Pending<'_> {
    pub(crate) fn finish(self) -> Option<Frame420> {
        let g = self.g;
        let l = self.layout;
        let read = |view: &[u8]| Ok(if l.sample == 2 { Frame420::Bits10(l.read(view)?) } else { Frame420::Bits8(l.read(view)?) });
        g.transfers.count(false, l.size() as usize);
        let (result, reuse) = match self.queued {
            Some((map, slot, output)) => (g.read_queued(map, read), Some((slot, output))),
            None => (g.read_mapped(&self.staging, read), None),
        };
        let planes = result.map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 readback: {err}")).ok()?;
        g.check_health().ok()?;
        if let Some((slot, output)) = reuse {
            slot.recycle(Buffers { output, staging: Some(self.staging) });
        }
        Some(planes)
    }
}

/// Ten-bit output can take either byte or floating-point RGB. Only the former
/// has an RGB quantisation step that can be dithered.
#[derive(Clone, Copy)]
pub(crate) enum Conversion {
    Rgb8(Yuv420),
    Main10,
}

impl Conversion {
    fn output(self) -> Yuv420 {
        match self {
            Self::Rgb8(to) => to,
            Self::Main10 => Codes420::Ten.into(),
        }
    }
}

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
        Layout::new(w, h, conversion.output(), &self.ctx.device.limits())?;
        let yp = self.ctx.yuv_pipe()?;
        // The encoder goes before the wait: its textures return to the pool for the next frame.
        let planes = {
            let mut e = Enc::new(&self.ctx);
            let img = walk::render(&mut e, r, comp, t)?;
            start(&mut e, yp, &img, bg, conversion)?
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

fn record<'e>(e: &'e mut Enc<'_>, yp: &YuvPipe, img: &GpuImage, layout: Layout, output: &Output) -> &'e mut wgpu::CommandEncoder {
    let g = e.g;
    let view = img.texture.create_view(&Default::default());
    let group = g.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("yuv420"),
        layout: &yp.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: output.uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 2, resource: output.storage.as_entire_binding() },
        ],
    });
    let enc = e.record_pair(img);
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("yuv420"), timestamp_writes: None });
        pass.set_pipeline(&yp.pipe);
        pass.set_bind_group(0, &group, &[]);
        let (x, y) = layout.groups();
        pass.dispatch_workgroups(x, y, 1);
    }
    enc
}

/// Record the conversion of `img` over `bg` and submit it.
pub(crate) fn start<'a>(e: &mut Enc<'a>, yp: &'a YuvPipe, img: &GpuImage, bg: [f32; 3], conversion: Conversion) -> Option<Pending<'a>> {
    let (w, h) = (img.width, img.height);
    let g = e.g;
    if !g.can_wait() {
        return None;
    }
    let layout = Layout::new(w, h, conversion.output(), &g.device.limits())?;
    let size = layout.size();
    let params = parameters(layout, bg, conversion);
    let (slot, cached) = match Slot::reserve(&yp.pool, size) {
        Some((slot, cached)) => (Some(slot), cached),
        None => (None, None),
    };
    let reused = cached.is_some();
    let Buffers { output, staging } =
        Buffers::prepare(&g.device, size, params, cached, true).map_err(|err| log::warn!(target: "effectcraft_gpu", "yuv420 buffers: {err}")).ok()?;
    let staging = staging?;
    record(e, yp, img, layout, &output).copy_buffer_to_buffer(&output.storage, 0, &staging, 0, size);
    e.submit();
    e.last_submission()?;
    let done = g.work_done()?;
    *g.ahead.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
    let queued = if let Some(slot) = slot {
        let map = g.queue_map(&staging, Arc::clone(&slot.pin)).map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 map: {err}")).ok()?;
        Some((map, slot, output))
    } else {
        None
    };
    log::trace!(target: "effectcraft_gpu", "packed readback submitted: {size} bytes, queued={}, reused={reused}", queued.is_some());
    Some(Pending { g, staging, queued, layout })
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
        super::start(&mut Enc::new(&g.ctx), yp, &src, bg, Conversion::Rgb8(to))?.finish()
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
        for (name, plane, bytes, stride, max) in [
            ("Y", &p.y, y.as_slice(), 2, 940),
            ("U", &p.u, uv.as_slice(), 4, 960),
            ("V", &p.v, &uv[2..], 4, 960),
        ] {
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
            let pack = |conversion| super::start(&mut Enc::new(&g.ctx), &yp, &src, bg, conversion).unwrap().finish().unwrap();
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
        let pool = std::sync::Mutex::new(super::Pool::default());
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
    fn packed_frames_reuse_only_unmapped_planes_and_keep_overflow_packed() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let submit = |seed, to: Yuv420, bg| {
            let img = noise(97, 61, seed);
            let src = g.ctx.upload_image(&img).unwrap();
            let p = super::start(&mut Enc::new(&g.ctx), &yp, &src, bg, Conversion::Rgb8(to)).unwrap();
            (p, to.over(&img, bg))
        };
        let eight = Yuv420::from(Codes420::Eight);
        let mut live: Vec<_> = (0..super::SLOTS).map(|i| submit(2 * i as u32 + 1, eight, [0.0; 3])).collect();
        assert!(live.iter().all(|(p, _)| p.queued.is_some()));
        let (overflow, want) = submit(31, Codes420::Ten.into(), [0.3; 3]);
        assert!(overflow.queued.is_none());
        assert_parity(g, &overflow.finish().unwrap(), &want, 0.0005, "one-shot packed read");

        // Finishing the last frame first also delivers the earlier callbacks. Their
        // mappings are still owned, even when the queue has finished writing them.
        let (last, want) = live.pop().unwrap();
        let staging = last.staging.clone();
        let out = last.queued.as_ref().unwrap().2.storage.clone();
        assert_parity(g, &last.finish().unwrap(), &want, 0.0005, "last");
        let (next, want) = submit(45, Yuv420 { codes: Codes420::EightMean, dither: true }, [0.1, 0.2, 0.3]);
        assert_eq!(next.staging, staging);
        assert_eq!(next.queued.as_ref().unwrap().2.storage, out);
        drop(live.pop().unwrap());
        yp.trim();
        assert_parity(g, &next.finish().unwrap(), &want, 0.0005, "new parameters");
        for (p, want) in live {
            assert_parity(g, &p.finish().unwrap(), &want, 0.0005, "earlier");
        }
        assert!(yp.pool.lock().unwrap().free.is_empty(), "trim invalidates outstanding returns");
    }

    #[test]
    fn loss_before_consumption_discards_packed_frames() {
        let Some(_) = crate::tests::gpu() else { return };
        let g = crate::Gpu::try_headless().unwrap();
        let yp = g.ctx.yuv_pipe().unwrap();
        let src = g.ctx.upload_image(&noise(97, 61, 7)).unwrap();
        let submit = || super::start(&mut Enc::new(&g.ctx), yp, &src, [0.0; 3], Conversion::Rgb8(Yuv420::default()));
        let pending = submit().unwrap();
        g.ctx.device_failure_notifier()("lost during packed readback".into());
        assert!(pending.finish().is_none());
        assert!(yp.pool.lock().unwrap().free.is_empty());
        assert!(submit().is_none());
        assert!(g.ctx.check_health().unwrap_err().contains("lost during packed readback"));
    }

    #[test]
    fn plane_slots_include_both_padded_buffers_and_shrink_at_8k() {
        let ten = Yuv420::from(Codes420::Ten);
        let layout = |w, h| Layout::new(w, h, ten, &wgpu::Limits::default()).unwrap();
        let odd = layout(65, 33);
        let pair = 2 * odd.size() + 32;
        assert!(odd.slots(pair * 2 - 1) < odd.slots(pair * 2));
        let uhd = layout(3840, 2160);
        let large = layout(7680, 4320);
        assert!(uhd.slots(u64::MAX) > large.slots(u64::MAX));
        assert!(large.slots(u64::MAX) > 0);
        assert!(large.slots(u64::MAX) as u64 * 2 * large.size() <= super::POOL_BYTES);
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
                let p = super::start(&mut Enc::new(&g.ctx), &yp, &src, bg, Conversion::Rgb8(to)).unwrap();
                (p, to.over(&img, bg))
            };
            let mut pending = std::collections::VecDeque::new();
            for i in 0..layout.slots(u64::MAX) {
                pending.push_back(submit(2 * i as u32 + 1));
            }
            assert!(super::Slot::reserve(&yp.pool, layout.size()).is_none(), "busy staging buffers cannot be overwritten");
            let (first, want) = pending.pop_front().unwrap();
            let first_buffer = first.staging.clone();
            assert_parity(g, &first.finish().unwrap(), &want, 0.0005, "oldest");
            let (next, want) = submit(49);
            assert_eq!(next.staging, first_buffer);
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
            let rgba = times.map(|t| g.comp_frame(&r, s.cid, t).expect("rgba frame"));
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
