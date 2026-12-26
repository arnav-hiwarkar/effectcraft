//! Export frames converted on the device to the encoder's 4:2:0 planes ([`Yuv420`], see
//! `shaders/yuv.wgsl`): a 4K frame reads back 12 MB of planes (25 MB at 10 bits) instead of
//! 133 MB of RGBA f32, and the CPU skips packing it to RGBA8 and converting that.

use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use wgpu::util::DeviceExt;

use crate::context::{Enc, GpuImage};

pub(crate) struct YuvPipe {
    bgl: wgpu::BindGroupLayout,
    pipe: wgpu::ComputePipeline,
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
            YuvPipe { bgl, pipe }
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

/// A frame whose planes the device is making.
pub(crate) struct Pending {
    staging: wgpu::Buffer,
    layout: Layout,
    submission: Option<wgpu::SubmissionIndex>,
}

impl Pending {
    /// Wait for the planes.
    pub(crate) fn finish(self, g: &crate::GpuContext) -> Option<Frame420> {
        let l = self.layout;
        g.transfers.count(false, l.size() as usize);
        g.read_mapped(&self.staging, self.submission, |view| Ok(if l.sample == 2 { Frame420::Bits10(l.read(view)?) } else { Frame420::Bits8(l.read(view)?) }))
            .map_err(|err| log::error!(target: "effectcraft_gpu", "yuv420 readback: {err}"))
            .ok()
    }
}

/// Record the conversion of `img` over `bg` and submit it. `None`: the planes exceed the device's
/// buffer limits, or buffer allocation failed.
pub(crate) fn start(e: &mut Enc, yp: &YuvPipe, img: &GpuImage, bg: [f32; 3], to: Yuv420) -> Option<Pending> {
    let (w, h) = (img.width, img.height);
    let g = e.g;
    let layout = Layout::new(w, h, to, &g.device.limits())?;
    let size = layout.size();
    let mut params = [0u8; 32];
    // (the flags of `yuv.wgsl`)
    let codes = match to.codes {
        Codes420::Eight => 0,
        Codes420::Ten => 1,
        Codes420::EightMean => 2,
    };
    let flags = codes | (u32::from(to.dither) << 2);
    for (i, v) in [w, h, layout.stride, flags].into_iter().enumerate() {
        params[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, v) in [bg[0], bg[1], bg[2], 1.0].into_iter().enumerate() {
        params[16 + i * 4..16 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let (out, stg, ub) = match crate::context::init_resource(&g.device, "yuv420 buffers", || {
        let out = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv420 out"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let stg = g.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv420 staging"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ub = g.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("yuv420 params"),
            contents: &params,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        (out, stg, ub)
    }) {
        Ok(buffers) => buffers,
        Err(err) => {
            log::warn!(target: "effectcraft_gpu", "yuv420 buffers: {err}");
            return None;
        }
    };
    let view = img.texture.create_view(&Default::default());
    let group = g.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("yuv420"),
        layout: &yp.bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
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
        enc.copy_buffer_to_buffer(&out, 0, &stg, 0, size);
    }
    e.submit();
    let submission = e.last_submission();
    *g.ahead.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = submission.clone().map(|s| (std::thread::current().id(), s));
    Some(Pending { staging: stg, layout, submission })
}

#[cfg(test)]
pub(crate) mod tests {
    use effectcraft_raster::Image;
    use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};

    use super::Layout;
    use crate::context::Enc;

    /// Every way an encoder takes its planes, below and above 8 bpc.
    pub(crate) fn ways() -> impl Iterator<Item = Yuv420> {
        [Codes420::Eight, Codes420::EightMean, Codes420::Ten].into_iter().flat_map(|codes| [false, true].map(|dither| Yuv420 { codes, dither }))
    }

    /// `img` converted on the device and read back.
    pub(crate) fn convert(g: &crate::Gpu, yp: &super::YuvPipe, img: &Image, bg: [f32; 3], to: Yuv420) -> Option<Frame420> {
        let src = g.ctx.upload_image(img).expect("upload");
        super::start(&mut Enc::new(&g.ctx), yp, &src, bg, to)?.finish(&g.ctx)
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
