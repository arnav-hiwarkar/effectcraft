//! Export frames converted on the device to 4:2:0 planes or packed RGBA8 (see
//! `shaders/yuv.wgsl`): a 4K frame reads back 12 MB of planes (25 MB at 10 bits) instead of
//! 133 MB of RGBA f32, and the CPU skips packing it to RGBA8 and converting that.

use effectcraft_raster::yuv::{Codes420, Frame420, Planes};
use effectcraft_render::packed::{PackedFrame, RING_BYTES, RING_SLOTS, Request, RgbaMode, Sink};
use wgpu::util::DeviceExt;

use crate::context::{Enc, GpuImage};

pub(crate) struct YuvPipe {
    bgl: wgpu::BindGroupLayout,
    pipe: wgpu::ComputePipeline,
    ring: std::sync::Mutex<Ring>,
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
            YuvPipe { bgl, pipe, ring: Default::default() }
        })
    }
}

/// Where the planes of a frame are in the kernel's buffer, each row padded to
/// whole invocations (8 luma samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    w: u32,
    h: u32,
    /// Samples from one luma row to the next.
    stride: u32,
    /// Bytes of a sample.
    sample: u32,
    to: Request,
    bytes: u64,
}

impl Layout {
    /// `None`: an empty frame, or one whose buffer or dispatch is larger than `limits` allow.
    pub(crate) fn new(w: u32, h: u32, to: impl Into<Request>, limits: &wgpu::Limits) -> Option<Layout> {
        let to = to.into();
        // The shader packs successive bytes into low-to-high bits of a word.
        if cfg!(target_endian = "big") {
            return None;
        }
        let size = to.sink.buffer_bytes(w, h)?;
        let sample = match to.sink {
            Sink::P010 | Sink::I420(Codes420::Ten) => 2,
            Sink::Rgba8(_) => 4,
            _ => 1,
        };
        let l = Layout { w, h, stride: w.checked_next_multiple_of(8)?, sample, to, bytes: size };
        let (x, y) = l.groups();
        (w.max(h) <= limits.max_texture_dimension_2d
            && size <= RING_BYTES / 2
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
        self.bytes
    }

    fn read(self, view: &[u8]) -> Result<PackedFrame, String> {
        let (y, c) = self.planes();
        let (y, c) = (y as usize, c as usize);
        let row = (self.stride * self.sample) as usize;
        let width = (self.w * self.sample) as usize;
        let height = self.h as usize;
        let plane = |from: usize, len: usize| view.get(from..from + len).ok_or("short GPU readback");
        let luma = plane(0, y)?;
        let ch = height.div_ceil(2);
        use crate::readback::rows;
        Ok(match self.to.sink {
            Sink::Rgba8(_) => PackedFrame::Rgba8(rows(luma, width, row, height)?),
            Sink::Nv12 => PackedFrame::Nv12 { y: rows(luma, width, row, height)?, uv: rows(plane(y, 2 * c)?, width, row, ch)? },
            Sink::P010 => PackedFrame::P010 { y: rows(luma, width, row, height)?, uv: rows(plane(y, 2 * c)?, width, row, ch)? },
            Sink::I420(Codes420::Ten) => PackedFrame::I420(Frame420::Bits10(self.planar(view)?)),
            Sink::I420(_) => PackedFrame::I420(Frame420::Bits8(self.planar(view)?)),
            Sink::Vp9Alpha { .. } => PackedFrame::Vp9Alpha { colour: self.planar(view)?, alpha: rows(plane(y + 2 * c, y)?, width, row, height)? },
        })
    }

    /// The planes in `view` without their padding, copied once.
    fn planar<T: bytemuck::Pod>(self, view: &[u8]) -> Result<Planes<T>, String> {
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

impl Layout {
    pub(crate) fn slots(self, budget: u64) -> usize {
        (budget.min(RING_BYTES) / self.size() / 2).min(RING_SLOTS as u64) as usize
    }
}

struct Buffers {
    out: wgpu::Buffer,
    staging: wgpu::Buffer,
    uniform: wgpu::Buffer,
    params: [u8; 32],
}

#[derive(Default)]
struct Ring {
    free: Vec<Buffers>,
    busy: usize,
    busy_bytes: u64,
    generation: u64,
}

impl Ring {
    fn bytes(&self) -> u64 {
        self.busy_bytes + self.free.iter().map(|b| b.out.size() * 2).sum::<u64>()
    }
}

/// Reserve before rendering. Never block a producer that may itself have to drain the ring.
pub(crate) struct Slot<'a> {
    pipe: &'a YuvPipe,
    layout: Layout,
    generation: u64,
    buffers: Option<Buffers>,
    reusable: bool,
}

impl YuvPipe {
    pub(crate) fn reserve(&self, layout: Layout) -> Option<Slot<'_>> {
        let mut ring = self.ring.lock().ok()?;
        let bytes = layout.size().checked_mul(2)?;
        if ring.busy >= RING_SLOTS || bytes > RING_BYTES.saturating_sub(ring.busy_bytes) {
            return None;
        }
        let buffers = ring.free.iter().position(|b| b.out.size() == layout.size()).map(|i| ring.free.swap_remove(i));
        while ring.busy + ring.free.len() >= RING_SLOTS || ring.bytes() + bytes > RING_BYTES {
            ring.free.pop()?;
        }
        ring.busy += 1;
        ring.busy_bytes += bytes;
        Some(Slot { pipe: self, layout, generation: ring.generation, buffers, reusable: false })
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.ring.lock().map_or(0, |r| r.bytes())
    }

    pub(crate) fn trim(&self) {
        if let Ok(mut ring) = self.ring.lock() {
            ring.free.clear();
            ring.generation = ring.generation.wrapping_add(1);
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Ok(mut ring) = self.pipe.ring.lock() {
            ring.busy -= 1;
            ring.busy_bytes -= self.layout.size() * 2;
            if self.reusable
                && self.generation == ring.generation
                && let Some(buffers) = self.buffers.take()
            {
                ring.free.push(buffers);
            }
        }
    }
}

/// A frame whose planes the device is making. A cancelled or failed map discards
/// its buffers. Only a successful read, after unmapping, returns them for reuse.
pub(crate) struct Pending<'a> {
    map: crate::context::QueuedMap,
    slot: Slot<'a>,
}

impl Pending<'_> {
    #[cfg(test)]
    fn finish(self, g: &crate::GpuContext) -> Option<Frame420> {
        let PackedFrame::I420(p) = self.packed(g)? else { return None };
        Some(p)
    }

    pub(crate) fn packed(mut self, g: &crate::GpuContext) -> Option<PackedFrame> {
        let l = self.slot.layout;
        g.transfers.count(false, l.size() as usize);
        let planes = g.read_queued(self.map, |view| l.read(view)).map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 readback: {err}")).ok()?;
        g.check_health().ok()?;
        self.slot.reusable = true;
        Some(planes)
    }
}

/// Record the conversion of `img` over `bg` and submit it.
pub(crate) fn start<'a>(e: &mut Enc, mut slot: Slot<'a>, img: &GpuImage, bg: [f32; 3]) -> Option<Pending<'a>> {
    let (w, h) = (img.width, img.height);
    let g = e.g;
    let yp = slot.pipe;
    let layout = slot.layout;
    if (w, h) != (layout.w, layout.h) {
        return None;
    }
    let size = layout.size();
    let mut params = [0u8; 32];
    // (the flags of `yuv.wgsl`)
    let mode = |mode| match mode {
        RgbaMode::Over => 0,
        RgbaMode::Straight => 32,
        RgbaMode::Premultiplied => 64,
        RgbaMode::Matte => 128,
    };
    let format = match layout.to.sink {
        Sink::I420(Codes420::Eight) => 0,
        Sink::I420(Codes420::Ten) => 1,
        Sink::I420(Codes420::EightMean) => 2,
        Sink::Nv12 => 8,
        Sink::P010 => 8 | 1,
        Sink::Vp9Alpha { premultiplied } => 2 | 16 | mode(if premultiplied { RgbaMode::Premultiplied } else { RgbaMode::Straight }),
        Sink::Rgba8(m) => 256 | mode(m),
    };
    let flags = format | (u32::from(layout.to.dither) << 2);
    for (i, v) in [w, h, layout.stride, flags].into_iter().enumerate() {
        params[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, v) in [bg[0], bg[1], bg[2], 1.0].into_iter().enumerate() {
        params[16 + i * 4..16 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    if slot.buffers.as_ref().is_none_or(|b| b.params != params) {
        // Reuse both large buffers even when a second export with different
        // parameters gets this slot. Only the small uniform needs replacing.
        let buffers = crate::context::init_resource(&g.device, "yuv420 buffers", || {
            let uniform = g.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("yuv420 params"),
                contents: &params,
                usage: wgpu::BufferUsages::UNIFORM,
            });
            if let Some(old) = slot.buffers.take() {
                return Buffers { uniform, params, ..old };
            }
            let out = g.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("yuv420 out"),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let staging = g.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("yuv420 staging"),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            Buffers { out, staging, uniform, params }
        })
        .map_err(|err| log::warn!(target: "effectcraft_gpu", "yuv420 buffers: {err}"))
        .ok()?;
        slot.buffers = Some(buffers);
    }
    let Buffers { out, staging, uniform, .. } = slot.buffers.as_ref()?;
    let view = img.texture.create_view(&Default::default());
    let group = g.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("yuv420"),
        layout: &yp.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
        ],
    });
    {
        let enc = e.record(&[img]);
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("yuv420"), timestamp_writes: None });
            pass.set_pipeline(&yp.pipe);
            pass.set_bind_group(0, &group, &[]);
            let (x, y) = layout.groups();
            pass.dispatch_workgroups(x, y, 1);
        }
        enc.copy_buffer_to_buffer(out, 0, staging, 0, size);
    }
    e.submit();
    *g.ahead.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = g.work_done();
    let map = g.queue_map(staging).map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 map: {err}")).ok()?;
    Some(Pending { map, slot })
}

#[cfg(test)]
pub(crate) mod tests {
    use effectcraft_raster::Image;
    use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};

    use super::{Layout, PackedFrame, Request, RgbaMode, Sink};
    use crate::context::Enc;

    /// Every way an encoder takes its planes, below and above 8 bpc.
    pub(crate) fn ways() -> impl Iterator<Item = Yuv420> {
        [Codes420::Eight, Codes420::EightMean, Codes420::Ten].into_iter().flat_map(|codes| [false, true].map(|dither| Yuv420 { codes, dither }))
    }

    /// `img` converted on the device and read back.
    pub(crate) fn convert(g: &crate::Gpu, yp: &super::YuvPipe, img: &Image, bg: [f32; 3], to: Yuv420) -> Option<Frame420> {
        let src = g.ctx.upload_image(img).expect("upload");
        let slot = yp.reserve(Layout::new(src.width, src.height, to, &g.ctx.device.limits())?)?;
        super::start(&mut Enc::new(&g.ctx), slot, &src, bg)?.finish(&g.ctx)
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

    #[test]
    fn packed_sinks_match_the_finished_image() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let bg = [0.1, 0.7, 0.4];
        for (w, h) in [(1, 1), (17, 7), (130, 34)] {
            let mut img = noise(w, h, 9);
            for (p, a) in img.data.iter_mut().zip([f32::NAN, 0.5, 0.0, 0.1, 1.1, -0.2]) {
                *p = [0.1, 0.3, 0.45, a];
            }
            let src = g.ctx.upload_image(&img).unwrap();
            for sink in [
                Sink::Vp9Alpha { premultiplied: false },
                Sink::Vp9Alpha { premultiplied: true },
                Sink::Nv12,
                Sink::P010,
                Sink::Rgba8(RgbaMode::Straight),
                Sink::Rgba8(RgbaMode::Premultiplied),
                Sink::Rgba8(RgbaMode::Over),
                Sink::Rgba8(RgbaMode::Matte),
            ] {
                for dither in [false, true] {
                    let to = Request { sink, dither };
                    let layout = Layout::new(w, h, to, &g.ctx.device.limits());
                    if matches!(sink, Sink::Nv12 | Sink::P010) && (w | h) & 1 != 0 {
                        assert!(layout.is_none() && to.convert(&img, bg).is_none());
                        continue;
                    }
                    let slot = yp.reserve(layout.unwrap()).unwrap();
                    let before = g.ctx.transfer_stats();
                    let got = super::start(&mut Enc::new(&g.ctx), slot, &src, bg).unwrap().packed(&g.ctx).unwrap();
                    let after = g.ctx.transfer_stats();
                    assert_eq!(after.readbacks - before.readbacks, 1);
                    assert_eq!(after.readback_bytes - before.readback_bytes, sink.buffer_bytes(w, h).unwrap());
                    let want = to.convert(&img, bg).unwrap();
                    if g.ctx.software {
                        assert_eq!(got, want, "{w}x{h} {to:?}");
                    }
                    match (got, want) {
                        (PackedFrame::Vp9Alpha { colour, alpha }, PackedFrame::Vp9Alpha { colour: reference, alpha: a }) => {
                            assert_eq!(alpha, a);
                            assert_eq!(alpha[0], 0);
                            assert_parity(g, &Frame420::Bits8(colour), &Frame420::Bits8(reference), 0.001, "VP9 colour");
                        }
                        (PackedFrame::Nv12 { y, uv }, PackedFrame::Nv12 { y: luma, uv: chroma }) => {
                            assert_eq!((y.len(), uv.len()), (luma.len(), chroma.len()));
                            assert!(y.iter().chain(&uv).zip(luma.iter().chain(&chroma)).all(|(a, b)| a.abs_diff(*b) <= 1));
                        }
                        (PackedFrame::P010 { y, uv }, PackedFrame::P010 { y: luma, uv: chroma }) => {
                            assert_eq!((y.len(), uv.len()), (luma.len(), chroma.len()));
                            assert!(y.iter().chain(&uv).zip(luma.iter().chain(&chroma)).all(|(a, b)| a & 63 == 0 && a.abs_diff(*b) <= 4 << 6));
                        }
                        (PackedFrame::Rgba8(px), PackedFrame::Rgba8(reference)) => {
                            assert_eq!(px.len(), reference.len());
                            for (a, b) in px.chunks_exact(4).zip(reference.chunks_exact(4)) {
                                assert_eq!(a[3], b[3]);
                                assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1));
                            }
                        }
                        _ => panic!("wrong sink for {to:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn shared_slot_changes_format_without_reallocating_or_dithering_alpha() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let mut img = Image::new(255, 3);
        for (i, p) in img.data.iter_mut().enumerate() {
            let tie = ((i % 255) as f32 + 0.5) / 255.0;
            p[3] = [tie.next_down(), tie, tie.next_up()][i / 255];
        }
        let src = g.ctx.upload_image(&img).unwrap();
        let submit = |dither| {
            let to = Request { sink: Sink::Vp9Alpha { premultiplied: dither }, dither };
            let layout = Layout::new(img.width, img.height, to, &g.ctx.device.limits()).unwrap();
            super::start(&mut Enc::new(&g.ctx), yp.reserve(layout).unwrap(), &src, [0.0; 3]).unwrap()
        };
        let first = submit(false);
        let buffer = first.slot.buffers.as_ref().unwrap().staging.clone();
        let PackedFrame::Vp9Alpha { alpha, .. } = first.packed(&g.ctx).unwrap() else { panic!("missing alpha") };
        assert!(alpha.iter().copied().eq(img.to_rgba8().chunks_exact(4).map(|p| p[3])));
        let second = submit(true);
        assert_eq!(second.slot.buffers.as_ref().unwrap().staging, buffer);
        let PackedFrame::Vp9Alpha { alpha: other, .. } = second.packed(&g.ctx).unwrap() else { panic!("missing alpha") };
        assert_eq!(alpha, other);
    }

    #[test]
    fn plane_slots_include_both_padded_buffers_and_shrink_at_8k() {
        let ten = Yuv420::from(Codes420::Ten);
        let layout = |w, h| Layout::new(w, h, ten, &wgpu::Limits::default()).unwrap();
        let odd = layout(65, 33);
        let pair = 2 * odd.size();
        assert!(odd.slots(pair * 2 - 1) < odd.slots(pair * 2));
        let uhd = layout(3840, 2160);
        let large = layout(7680, 4320);
        assert!(uhd.slots(u64::MAX) > large.slots(u64::MAX));
        assert!(large.slots(u64::MAX) > 0);
        assert!(large.slots(u64::MAX) as u64 * 2 * large.size() <= super::RING_BYTES);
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
                let slot = yp.reserve(layout).expect("free ring slot");
                let p = super::start(&mut Enc::new(&g.ctx), slot, &src, bg).unwrap();
                (p, to.over(&img, bg))
            };
            let mut pending = std::collections::VecDeque::new();
            for i in 0..layout.slots(u64::MAX) {
                pending.push_back(submit(2 * i as u32 + 1));
            }
            assert!(yp.reserve(layout).is_none(), "busy staging buffers cannot be overwritten");
            let (first, want) = pending.pop_front().unwrap();
            let first_buffer = first.slot.buffers.as_ref().unwrap().staging.clone();
            assert_parity(g, &first.finish(&g.ctx).unwrap(), &want, 0.0005, "oldest");
            let (next, want) = submit(49);
            assert_eq!(next.slot.buffers.as_ref().unwrap().staging, first_buffer);
            pending.push_back((next, want));
            drop(pending.pop_front().unwrap());
            pending.push_back(submit(51));
            yp.trim();
            for (p, want) in pending {
                assert_parity(g, &p.finish(&g.ctx).unwrap(), &want, 0.0005, "after wrap");
            }
            assert_eq!(yp.bytes(), 0, "trimmed slots must not repopulate the pool");
            assert!(g.ctx.check_health().is_ok());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn loss_with_mixed_exports_outstanding_discards_the_whole_ring() {
        let Some(_) = crate::tests::gpu() else { return };
        let g = crate::Gpu::try_headless().unwrap();
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let img = g.ctx.upload_image(&noise(64, 32, 7)).unwrap();
        let submit = |sink| {
            let to = Request { sink, dither: true };
            let slot = yp.reserve(Layout::new(64, 32, to, &g.ctx.device.limits())?)?;
            super::start(&mut Enc::new(&g.ctx), slot, &img, [0.0; 3])
        };
        let a = submit(Sink::Vp9Alpha { premultiplied: false }).unwrap();
        let b = submit(Sink::P010).unwrap();
        let c = submit(Sink::Nv12).unwrap();
        assert!(submit(Sink::Nv12).is_none());
        drop(b);
        let d = submit(Sink::Rgba8(RgbaMode::Straight)).unwrap();
        g.ctx.device_failure_notifier()("test device loss".into());
        for pending in [c, a, d] {
            assert!(pending.packed(&g.ctx).is_none());
        }
        assert_eq!(yp.bytes(), 0);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn unwind_with_a_pending_map_releases_its_slot() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = super::YuvPipe::new(&g.ctx.device).unwrap();
        let layout = Layout::new(64, 32, Yuv420::default(), &g.ctx.device.limits()).unwrap();
        let img = g.ctx.upload_image(&noise(64, 32, 7)).unwrap();
        let pending = super::start(&mut Enc::new(&g.ctx), yp.reserve(layout).unwrap(), &img, [0.0; 3]).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _pending = pending;
            panic!("producer unwound");
        }));
        assert!(result.is_err());
        assert_eq!(yp.bytes(), 0);
        assert!(yp.reserve(layout).is_some());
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
