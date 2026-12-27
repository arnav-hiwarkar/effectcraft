//! Borrow the completed storage or staging mapping in this process.
//! The helper still reads from its negotiated exchange slot.

use std::sync::Mutex;

mod admission;
pub(super) use admission::Admission;
pub(super) mod composite;
pub(super) use composite::CompositePipe;

use effectcraft_project::ItemId;
use effectcraft_project::render_queue::ResizeQuality;
use effectcraft_raster::yuv::surface::Format;
use effectcraft_raster::yuv::{Codes420, Yuv420};
use effectcraft_render::{Pending420, Renderer, SurfaceLease, SurfaceResize};
use effectcraft_time::Tick;

use super::{Buffers, Conversion, Layout, Packing, Pending, Slot, Target, YuvPipe};
use crate::context::{Enc, QueuedMap};

impl Layout {
    pub(super) fn surface_bytes(self) -> Option<u64> {
        // No padded rows on the wire. Each shader invocation must own
        // whole words on both planes, including at the right edge.
        if self.stride != self.w || !self.w.is_multiple_of(2) || !self.h.is_multiple_of(2) {
            return None;
        }
        let y = u64::from(self.w * self.sample) * u64::from(self.h);
        Some(y + y / 2)
    }
}

impl YuvPipe {
    pub(super) fn surface_pipeline(&self, device: &wgpu::Device, resize: Option<SurfaceResize>) -> Option<&wgpu::ComputePipeline> {
        self.packing_pipeline(device, resize, true)
    }

    fn packing_pipeline(&self, device: &wgpu::Device, resize: Option<SurfaceResize>, semiplanar: bool) -> Option<&wgpu::ComputePipeline> {
        let filter = match resize.map(|r| r.quality) {
            None => 0,
            Some(ResizeQuality::Low) => 1,
            Some(ResizeQuality::High) => 2,
        };
        self.surface[usize::from(semiplanar)][filter]
            .get_or_init(|| {
                crate::context::init_resource(device, "packed 4:2:0 export", || {
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("packed 4:2:0 export"),
                        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/yuv.wgsl").into()),
                    });
                    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("packed 4:2:0 export"),
                        bind_group_layouts: &[Some(&self.bgl)],
                        immediate_size: 0,
                    });
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("packed 4:2:0 export"),
                        layout: Some(&layout),
                        module: &module,
                        entry_point: Some("yuv420"),
                        compilation_options: wgpu::PipelineCompilationOptions {
                            constants: &[("SEMIPLANAR", f64::from(u8::from(semiplanar))), ("RESIZE", filter as f64)],
                            ..Default::default()
                        },
                        cache: None,
                    })
                })
                .inspect_err(|e| log::warn!(target: "effectcraft_gpu", "packed 4:2:0 export unavailable: {e}"))
            })
            .as_ref()
            .ok()
    }
}

// Fields drop in this order. The receiver inside QueuedMap is single-reader.
// After completion only its unmap guard is needed, never a second receive.
struct Mapped {
    view: wgpu::BufferView,
    _map: Mutex<QueuedMap>,
    _release: ReturnBuffers,
}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        &self.view
    }
}

struct ReturnBuffers {
    buffers: Option<(Slot, Buffers)>,
    owner: std::sync::Arc<crate::readback::Readbacks>,
}

impl Drop for ReturnBuffers {
    fn drop(&mut self) {
        // Mapped drops its view and unmap guard first. A failed unmap
        // retires the owner, in which case discard the allocation.
        let Some((slot, buffers)) = self.buffers.take() else { return };
        if self.owner.check().is_ok() {
            slot.recycle(buffers);
        } else {
            super::Pool::retire(&slot.pool);
        }
    }
}

impl Pending<'_> {
    fn copy_surface(self) -> Option<Vec<u8>> {
        let size = self.layout.surface_bytes()?;
        let pipe = self.owner.pipe;
        let bytes = self.finish_with(|view, copied| {
            if view.len() as u64 != size {
                return Err("unexpected surface readback length".into());
            }
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(view.len()).map_err(|e| e.to_string())?;
            bytes.extend_from_slice(view);
            *copied = size;
            Ok(bytes)
        })?;
        pipe.copied_surface(size);
        Some(bytes)
    }

    fn lease(self, format: Format) -> Option<SurfaceLease> {
        let size = self.layout.surface_bytes()?;
        let waiting = web_time::Instant::now();
        let view = self.owner.g.queued_view(&self.map).inspect_err(|e| log::error!(target: "effectcraft_gpu", "surface map: {e}")).ok()?;
        let wait = waiting.elapsed();
        if view.len() as u64 != size || self.owner.g.check_health().is_err() {
            return None;
        }
        let owner = self.map.owner.clone();
        let storage = Box::new(Mapped { view, _map: Mutex::new(self.map), _release: ReturnBuffers { buffers: Some((self.slot, self.buffers)), owner } });
        self.owner.pipe.leased(size, wait);
        Some(SurfaceLease { format, size: (self.layout.w, self.layout.h), storage })
    }
}

pub(super) fn conversion(format: Format) -> Conversion {
    match format {
        Format::Nv12 { dither } => Conversion::Rgb8(Yuv420 { codes: Codes420::Eight, dither }),
        Format::P010Le => Conversion::Main10,
    }
}

impl crate::Gpu {
    pub(crate) fn admit_half_surface(&self, format: Format, resize: SurfaceResize) -> Option<()> {
        let g = &self.ctx;
        if g.software || !g.can_readback() || g.deferred.is_some() {
            return None;
        }
        g.check_health().ok()?;
        let (w, h) = resize.size;
        let mode = conversion(format);
        Layout::new(w, h, mode.output(), &g.device.limits())?.movie().surface_bytes()?;
        g.yuv_pipe()?.admitted(g, Some(resize), mode, Some(format))?;
        g.check_health().ok()
    }

    pub(crate) fn start_resized_planes(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        bg: [f32; 3],
        conversion: Conversion,
        resize: SurfaceResize,
    ) -> Option<Pending420<'_>> {
        let g = &self.ctx;
        let size = self.surface_source(r, comp, t, bg, Some(resize))?;
        let pipe = g.yuv_pipe()?;
        let pipeline = pipe.admitted(g, Some(resize), conversion, None)?;
        let packing = Packing { target: Target::movie(&g.device), pipeline, resize: Some(resize) };
        let pending = super::start_for(&mut Enc::new(g), pipe, size, bg, conversion, packing, |e| crate::walk::render(e, r, comp, t))?;
        Some(Pending420::new(move || pending.finish()))
    }

    pub(crate) fn start_surface_copy(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        bg: [f32; 3],
        format: Format,
        resize: Option<SurfaceResize>,
    ) -> Option<Pending420<'_, Vec<u8>>> {
        let target = Target::TemporarySurface { staged: Target::movie(&self.ctx.device).staged() };
        let pending = self.pack_surface(r, comp, t, bg, (format, resize), target)?;
        Some(Pending420::new(move || pending.copy_surface()))
    }

    fn surface_source(&self, r: &Renderer, comp: ItemId, t: Tick, bg: [f32; 3], resize: Option<SurfaceResize>) -> Option<(u32, u32)> {
        let g = &self.ctx;
        if g.software || !g.can_readback() || g.deferred.is_some() || r.opts.roi.is_some() || !bg.into_iter().all(f32::is_finite) {
            return None;
        }
        g.check_health().ok()?;
        let size = crate::walk::frame_size(r, comp, t)?;
        resize.is_none_or(|r| r.supported(size)).then_some(size)
    }

    pub(crate) fn start_surface(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        bg: [f32; 3],
        format: Format,
        resize: Option<SurfaceResize>,
    ) -> Option<Pending420<'_, SurfaceLease>> {
        let target = if Target::movie(&self.ctx.device).staged() { Target::StagedSurface } else { Target::Surface };
        let pending = self.pack_surface(r, comp, t, bg, (format, resize), target)?;
        Some(Pending420::new(move || pending.lease(format)))
    }

    fn pack_surface(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        bg: [f32; 3],
        (format, resize): (Format, Option<SurfaceResize>),
        target: Target,
    ) -> Option<Pending<'_>> {
        let g = &self.ctx;
        let size = self.surface_source(r, comp, t, bg, resize)?;
        let (w, h) = resize.map_or(size, |r| r.size);
        let bytes = Layout::new(w, h, conversion(format).output(), &g.device.limits())?.movie().surface_bytes()?;
        let pipe = g.yuv_pipe()?;
        // A temporary map is a pressure escape only. Don't replay a
        // compositor failure just to change the host delivery format.
        if matches!(target, Target::TemporarySurface { .. }) && pipe.pool.lock().ok()?.can_lease(target.charge(bytes)?) {
            return None;
        }
        let pipeline = pipe.admitted(g, resize, conversion(format), Some(format))?;
        super::start_for(&mut Enc::new(g), pipe, size, bg, conversion(format), Packing { target, pipeline, resize }, |e| {
            let bgra = pipe.bgra.is_some() && resize.is_none() && matches!(format, Format::Nv12 { .. });
            if pipe.bgra.is_some() && !bgra {
                log::warn!(target: "effectcraft_gpu", "BGRA control requires unresized NV12, keeping the requested surface");
            }
            if resize.is_some() || bgra {
                return crate::walk::render(e, r, comp, t).map(Into::into);
            }
            composite::render(e, pipe, r, comp, t, size, composite::Output::Surface)
        })
    }
}

#[cfg(test)]
mod resize;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yuv::{start_for, start_image, tests::noise};
    use effectcraft_raster::yuv::Frame420;

    #[test]
    fn tight_rows_require_whole_words_without_rounding_the_wire_width() {
        let bytes = |w, h, codes: Codes420| Layout::new(w, h, codes.into(), &wgpu::Limits::default()).unwrap().movie().surface_bytes();
        assert!(bytes(66, 34, Codes420::Eight).is_none());
        assert!(bytes(68, 33, Codes420::Eight).is_none());
        assert!(bytes(65, 34, Codes420::Ten).is_none());
        assert_eq!(bytes(66, 34, Codes420::Ten), Some(66 * 34 * 3));
        assert_eq!(bytes(68, 34, Codes420::Eight), Some(68 * 34 * 3 / 2));
    }

    #[test]
    fn bgra_control_preserves_nv12_bytes_and_never_rounds_deep_surfaces() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let mut ordinary = YuvPipe::new(&g.device).unwrap();
        ordinary.bgra = None;
        let mut control = YuvPipe::new(&g.device).unwrap();
        control.bgra = Some(Default::default());
        let size = (68, 34);
        let src = g.upload_image(&noise(size.0, size.1, 83)).unwrap();
        for format in [Format::Nv12 { dither: false }, Format::Nv12 { dither: true }, Format::P010Le] {
            let run = |pipe: &YuvPipe| {
                let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
                let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
                let before = *pipe.traffic.lock().unwrap();
                let pending = start_for(&mut Enc::new(g), pipe, size, [0.71, 0.11, 0.32], conversion(format), packing, |_| Some(src.clone())).unwrap();
                let lease = pending.lease(format).unwrap();
                let after = *pipe.traffic.lock().unwrap();
                (lease, after.texture_reads - before.texture_reads, after.storage_writes - before.storage_writes, after.map_bytes - before.map_bytes)
            };
            let (expected, reads, writes, mapped) = run(&ordinary);
            let (actual, via_reads, via_writes, via_mapped) = run(&control);
            assert_eq!(actual.bytes(), expected.bytes());
            assert_eq!(mapped, via_mapped, "only the final surface should cross the map");
            let extra = if matches!(format, Format::Nv12 { .. }) { u64::from(size.0 * size.1) * 4 } else { 0 };
            assert_eq!((via_reads, via_writes), (reads + extra, writes + extra));
        }
        assert!(control.bgra.as_ref().unwrap().bytes() > 0);
        control.trim();
        assert_eq!(control.bgra.as_ref().unwrap().bytes(), 0);
    }

    #[test]
    fn native_temporary_surface_keeps_pinned_leases_and_tight_chroma() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let pipe = YuvPipe::new(&g.device).unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        for (w, format) in [(68, Format::Nv12 { dither: true }), (66, Format::P010Le)] {
            let size = (w, 34);
            let old = g.upload_image(&noise(w, 34, 41)).unwrap();
            let new = g.upload_image(&noise(w, 34, 43)).unwrap();
            let submit = |target, src: &crate::context::GpuImage| {
                let packing = Packing { target, pipeline, resize: None };
                start_for(&mut Enc::new(g), &pipe, size, [0.1; 3], conversion(format), packing, |_| Some(src.clone()))
            };
            let first = submit(Target::StagedSurface, &old).unwrap().lease(format).unwrap();
            let second = submit(Target::StagedSurface, &new).unwrap().lease(format).unwrap();
            assert_ne!(first.bytes(), second.bytes());
            assert!(submit(Target::StagedSurface, &new).is_none());
            let before = *pipe.traffic.lock().unwrap();
            let copied = submit(Target::TemporarySurface { staged: true }, &new).unwrap().copy_surface().unwrap();
            assert_eq!(copied, second.bytes());
            assert_ne!(copied, first.bytes());
            let after = *pipe.traffic.lock().unwrap();
            assert_eq!(after.leased_frames, before.leased_frames);
            assert_eq!(after.temporary_surface.map_bytes - before.temporary_surface.map_bytes, copied.len() as u64);
            assert_eq!(after.copied_surface_bytes - before.copied_surface_bytes, copied.len() as u64);
            drop(second);
            assert_eq!(submit(Target::StagedSurface, &old).unwrap().lease(format).unwrap().bytes(), first.bytes());
        }
    }

    #[test]
    fn staged_leases_charge_both_buffers_and_keep_the_mapped_copy_pinned() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let pipe = YuvPipe::new(&g.device).unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        let format = Format::P010Le;
        let size = (66, 34);
        let src = g.upload_image(&noise(size.0, size.1, 63)).unwrap();
        let submit = || {
            let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
            start_for(&mut Enc::new(g), &pipe, size, [0.0; 3], conversion(format), packing, |_| Some(src.clone()))
        };
        let first = submit().unwrap();
        let mapped = first.buffers.staging.clone().unwrap();
        let bytes = mapped.size();
        assert_eq!(first.buffers.bytes(), pipe.bytes());
        assert!(pipe.bytes() >= 2 * bytes);
        let held = first.lease(format).unwrap();
        let next = submit().unwrap().lease(format).unwrap();
        assert_eq!(held.bytes(), next.bytes());
        assert!(submit().is_none());
        let traffic = *pipe.traffic.lock().unwrap();
        assert_eq!(traffic.staging_reads, 2 * bytes);
        assert_eq!(traffic.staging_writes, traffic.leased_bytes);
        assert_eq!(traffic.host_reads + traffic.host_writes, 0);
        drop(held);
        let recycled = submit().unwrap();
        assert_eq!(recycled.buffers.mapped_buffer(), &mapped);
        assert_eq!(recycled.lease(format).unwrap().bytes(), next.bytes());
    }

    #[test]
    fn losing_a_device_with_a_borrowed_surface_discards_idle_history_on_release() {
        let Some(_) = crate::tests::gpu() else { return };
        let gpu = crate::Gpu::try_headless().unwrap();
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        let format = Format::P010Le;
        let src = g.upload_image(&noise(66, 34, 63)).unwrap();
        let lease = || {
            let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
            start_for(&mut Enc::new(g), pipe, (66, 34), [0.0; 3], conversion(format), packing, |_| Some(src.clone())).unwrap().lease(format).unwrap()
        };
        let held = lease();
        drop(lease());
        assert!(!pipe.pool.lock().unwrap().free.is_empty());
        let before = g.packed_movie_traffic();
        g.device_failure_notifier()("lost with outstanding surface".into());
        drop(held);
        assert!(pipe.pool.lock().unwrap().free.is_empty());
        assert!(Slot::reserve_for(&pipe.pool, 1024, Target::StagedSurface, true).is_none());
        assert_eq!(g.packed_movie_traffic(), before);
    }

    #[test]
    fn a_cancelled_map_exerts_pressure_only_until_its_queue_pin_drops() {
        let pool = std::sync::Arc::new(Mutex::new(crate::yuv::Pool::default()));
        let target = Target::StagedSurface;
        let size = 4096;
        let charge = target.charge(size).unwrap();
        let reserve = || Slot::reserve_for(&pool, size, target, false).unwrap().0;
        let held = reserve();
        let abandoned = reserve();
        let fence = abandoned.pin.clone();
        drop(abandoned);
        assert!(!pool.lock().unwrap().can_lease(charge));
        drop(fence);
        // The temporary-copy path consults pressure before the next reserve.
        assert!(pool.lock().unwrap().can_lease(charge));
        assert_eq!(pool.lock().unwrap().bytes(), charge);
        drop(held);
        assert_eq!(pool.lock().unwrap().bytes(), 0);
    }

    #[test]
    fn staged_surface_rejects_planar_history_and_patches_both_planes_after_trim() {
        use effectcraft_project::BitDepth;
        use effectcraft_render::{Backend, LayerCache, RenderOpts};

        use crate::Gpu;
        use crate::tests::{Pattern, Scene, set, v3};

        let Some(g) = crate::tests::gpu() else { return };
        let full = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        // At 128 px both layouts have the same byte count. At 66 px P010
        // has tighter chroma rows than two word-aligned planar channels.
        for (w, format) in [(128, Format::Nv12 { dither: true }), (66, Format::P010Le)] {
            let mut ctx = g.ctx.without_kernel("pointwise");
            ctx.damage = Some(Default::default());
            let gpu = Gpu::from_context(ctx);
            let mut s = Scene::new(BitDepth::Bpc32);
            let size = (w, 64);
            s.comp.width = w;
            s.comp.height = size.1;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            let base = s.solid([0.23, 0.31, 0.74], w, size.1);
            s.push(base);
            let mut card = s.solid([0.94, 0.11, 0.54], 7, 5);
            card.out_point = Tick::from_seconds_f64(0.5);
            set(&mut card, "transform/position", v3(f64::from(w) - 2.0, 56.0));
            s.push(card);
            let cache = LayerCache::new(8 << 20);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
            r.cache = Some(&cache);
            let bg = [0.1, 0.4, 0.8];
            let lease = |gpu: &Gpu, t| {
                let g = gpu.context();
                let pipe = g.yuv_pipe().unwrap();
                let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
                let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
                let pending = start_for(&mut Enc::new(g), pipe, size, bg, conversion(format), packing, |e| crate::walk::render(e, &r, s.cid, t)).unwrap();
                pending.lease(format).unwrap()
            };
            let pipe = gpu.ctx.yuv_pipe().unwrap();
            let packing = Packing { target: Target::Staged, pipeline: &pipe.pipe, resize: None };
            let seed = start_for(&mut Enc::new(&gpu.ctx), pipe, size, bg, conversion(format), packing, |e| crate::walk::render(e, &r, s.cid, Tick::ZERO));
            seed.unwrap().finish().unwrap();
            assert_eq!(lease(&gpu, Tick::ZERO).bytes(), lease(&full, Tick::ZERO).bytes());
            let before = gpu.ctx.packed_movie_traffic();
            let t = Tick::from_seconds_f64(0.75);
            assert_eq!(lease(&gpu, t).bytes(), lease(&full, t).bytes());
            let after = gpu.ctx.packed_movie_traffic();
            let copied = after.staging_writes - before.staging_writes;
            assert_eq!(after.padding, before.padding, "tight semiplanar patches have no planar word padding");
            assert!(copied > 0 && copied < after.map_bytes - before.map_bytes);
            assert_eq!(after.surface.staging_payload - before.surface.staging_payload, copied);
            assert_eq!(after.surface.host_payload, before.surface.host_payload);
            assert_eq!(after.surface.copy_bytes() - before.surface.copy_bytes(), 2 * u128::from(copied));
        }
    }

    #[test]
    fn direct_surface_matches_planar_codes_and_stays_pinned_through_reuse() {
        let Some(_) = crate::tests::gpu() else { return };
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let feature = wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        if !adapter.features().contains(feature) {
            return;
        }
        let mut descriptor = crate::context::device_descriptor(wgpu::Limits::default());
        descriptor.required_features = feature;
        let (device, queue) = pollster::block_on(adapter.request_device(&descriptor)).unwrap();
        let gpu = crate::Gpu::new(&adapter, device, queue).unwrap();
        compare_leases(gpu.context(), false);
    }

    #[test]
    fn staged_surface_maps_tight_bytes_and_keeps_both_buffers_pinned() {
        let Some(gpu) = crate::tests::gpu() else { return };
        compare_leases(gpu.context(), true);
    }

    #[test]
    fn staging_charges_both_buffers_before_admitting_a_surface() {
        use crate::yuv::{POOL_BYTES, Pool, SLOTS};
        let pool = std::sync::Arc::new(Mutex::new(Pool::default()));
        let limit = POOL_BYTES / (SLOTS as u64 + 1);
        let reserve = |size, staged| Slot::reserve_for(&pool, size, if staged { Target::StagedSurface } else { Target::Surface }, true);
        assert!(reserve(limit / 2, false).is_some());
        assert!(reserve(limit / 2, true).is_none(), "the uniform would exceed the slot budget");
        let uhd = 3840 * 2160 * 3;
        let (first, _) = reserve(uhd, true).unwrap();
        let (second, _) = reserve(uhd, true).unwrap();
        assert!(pool.lock().unwrap().busy_bytes() > 4 * uhd);
        assert!(reserve(uhd, false).is_none());
        assert!(Slot::reserve_for(&pool, uhd, Target::Staged, false).is_some());
        drop((first, second));
    }

    fn compare_leases(g: &crate::GpuContext, staged: bool) {
        let pipe = g.yuv_pipe().unwrap();
        pipe.trim();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        let bg = [0.24, 0.51, 0.13];
        for (w, format) in [(68, Format::Nv12 { dither: false }), (68, Format::Nv12 { dither: true }), (66, Format::P010Le)] {
            let size = (w, 34);
            let src = g.upload_image(&noise(w, 34, w)).unwrap();
            let mode = conversion(format);
            let start = g.packed_movie_traffic();
            let planar = start_image(&mut Enc::new(g), pipe, &src, bg, mode).unwrap().finish().unwrap();
            let expected = match planar {
                Frame420::Bits8(p) => p.y.into_iter().chain(p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u, v])).collect::<Vec<_>>(),
                Frame420::Bits10(p) => p.y.into_iter().chain(p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u, v])).flat_map(|v| (v << 6).to_le_bytes()).collect(),
            };
            let target = if staged { Target::StagedSurface } else { Target::Surface };
            let submit = || start_for(&mut Enc::new(g), pipe, size, bg, mode, Packing { target, pipeline, resize: None }, |_| Some(src.clone()));
            let before = g.packed_movie_traffic();
            let a = submit().unwrap();
            let first = a.buffers.output.storage.clone();
            let mapped = a.buffers.mapped_buffer().clone();
            let b = submit().unwrap();
            let second = b.lease(format).unwrap();
            let held = a.lease(format).unwrap();
            assert_eq!(held.bytes(), expected);
            assert!(submit().is_none());
            let after = g.packed_movie_traffic();
            if staged {
                let bytes = 2 * expected.len() as u64;
                assert_eq!(after.staging_reads - before.staging_reads, bytes);
                assert_eq!(after.staging_writes - before.staging_writes, bytes);
                assert_eq!(after.copy_bytes() - before.copy_bytes(), 2 * u128::from(bytes));
            } else {
                assert_eq!(after.copy_bytes(), before.copy_bytes());
            }
            assert_eq!(after.acquired_views - before.acquired_views, after.leased_frames - before.leased_frames);
            assert_eq!(after.leased_bytes - before.leased_bytes, 2 * expected.len() as u64);
            assert_eq!(after.storage_writes - before.storage_writes, after.leased_bytes - before.leased_bytes);
            assert!(before.copy_bytes() > start.copy_bytes());
            drop(held);
            let next = submit().unwrap();
            assert_eq!(next.buffers.output.storage, first);
            assert_eq!(next.buffers.mapped_buffer(), &mapped);
            assert_eq!(second.bytes(), expected);
            pipe.trim();
            drop(second);
            drop(next.lease(format).unwrap());
            assert!(pipe.pool.lock().unwrap().free.is_empty());
        }
    }
}
