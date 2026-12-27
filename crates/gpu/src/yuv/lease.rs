//! Native, in-process packed 4:2:0 consumption. Only the result can escape.
//! The producer and consumer run consecutively on the compositor's queue.

mod device;
pub use device::{DeviceSurfaceFence, DeviceSurfaceSubmission};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use effectcraft_project::ItemId;
use effectcraft_raster::yuv::{Yuv420, surface::Format};
use effectcraft_render::Renderer;
use effectcraft_time::Tick;

use super::{Buffers, Conversion, Layout, MovieInput, MovieKernel, Path, Slot, Target, YuvPipe, damage, surface};
use crate::context::{Enc, init_resource};
use crate::{FrameError, Gpu, GpuContext, walk};

/// Exact full progressive frame expected by a compute consumer. The conversion
/// uses limited-range BT.709 with the same rounding and dither as host export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedFormat {
    pub width: u32,
    pub height: u32,
    pub conversion: Yuv420,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PackedError {
    Unsupported,
    WrongContext,
    StaleGeneration,
    Busy,
    Cancelled,
    TimedOut,
    AlreadyFinished,
    Device(String),
    Frame(FrameError),
}

/// A validated local compute pass. There is no external surface or platform
/// encoder bridge. A cache trim invalidates this consumer and all its tickets.
pub struct PackedConsumer<'g> {
    context: &'g GpuContext,
    generation: u64,
    layout: Layout,
    conversion: Conversion,
    surface: bool,
    input_bytes: u64,
    pipeline: wgpu::ComputePipeline,
    bindings: wgpu::BindGroupLayout,
    result_bytes: u64,
}

fn generation(pipe: &YuvPipe) -> Result<u64, PackedError> {
    pipe.pool.lock().map(|p| p.generation).map_err(|_| PackedError::StaleGeneration)
}

fn active(g: &GpuContext, cancel: &AtomicBool) -> Result<(), PackedError> {
    if cancel.load(Ordering::Acquire) {
        return Err(PackedError::Cancelled);
    }
    g.check_health().map_err(PackedError::Device)
}

impl Gpu {
    /// Compile a trusted in-process WGSL consumer for one exact format.
    /// Entry point `consume` receives ceil(width/64) × ceil(height/16) groups.
    /// Group 0 has three buffer bindings:
    ///
    /// * 0 uniform: vec4u(width, height, luma stride in samples, flags) then
    ///   vec4f(background RGB, 1). Flag bits 0, 1 and 2 mean ten-bit, mean
    ///   chroma and dither respectively.
    /// * 1 read-only storage: packed Y, U, V in that order, low sample first
    ///   in each u32. Ten-bit codes occupy the low bits of 16-bit lanes.
    ///   Luma stride rounds up to eight samples. Chroma has half that stride
    ///   and ceil(height/2) rows. Ignore padding beyond active samples.
    /// * 2 read-write storage: a fresh zeroed result of `result_bytes`.
    ///
    /// The consumer cannot retain a binding to reusable input. Only use shaders
    /// supplied by the application that implement this exact layout.
    pub fn packed_consumer(&self, format: PackedFormat, shader: &str, result_bytes: u64) -> Result<PackedConsumer<'_>, PackedError> {
        self.compile_packed((format.width, format.height), Conversion::Rgb8(format.conversion), false, shader, result_bytes)
    }

    /// Compile a same-queue consumer for use with [Self::submit_packed].
    /// Uses [Self::packed_consumer]'s dispatch and bindings, but binding 1
    /// holds tight Y then interleaved UV. P010LE uses the high ten bits of
    /// each 16-bit lane and sets flag bit 3. The input stays private and
    /// can be reused after [PackedSubmission::try_finish] delivers the result.
    pub fn surface_consumer(&self, size: (u32, u32), format: Format, shader: &str, result_bytes: u64) -> Result<PackedConsumer<'_>, PackedError> {
        self.compile_packed(size, surface::conversion(format), true, shader, result_bytes)
    }

    fn compile_packed(
        &self,
        size: (u32, u32),
        conversion: Conversion,
        surface: bool,
        shader: &str,
        result_bytes: u64,
    ) -> Result<PackedConsumer<'_>, PackedError> {
        let g = self.context();
        g.check_health().map_err(PackedError::Device)?;
        let limits = g.device.limits();
        if !g.can_wait()
            || !g.fits(size.0, size.1)
            || result_bytes == 0
            || !result_bytes.is_multiple_of(4)
            || result_bytes > limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
        {
            return Err(PackedError::Unsupported);
        }
        let layout = Layout::new(size.0, size.1, conversion.output(), &limits).ok_or(PackedError::Unsupported)?;
        let (layout, input_bytes) = if surface {
            let tight = layout.movie();
            if tight.composite_groups(true).0 > limits.max_compute_workgroups_per_dimension {
                return Err(PackedError::Unsupported);
            }
            (tight, tight.surface_bytes().ok_or(PackedError::Unsupported)?)
        } else {
            (layout, layout.size())
        };
        if input_bytes.saturating_add(32).saturating_add(result_bytes) > super::POOL_BYTES {
            return Err(PackedError::Unsupported);
        }
        let pipe = g.yuv_pipe().ok_or(PackedError::Unsupported)?;
        let epoch = generation(pipe)?;
        let (pipeline, bindings) = init_resource(&g.device, "packed consumer", || {
            let binding = |binding, ty, bytes| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(bytes) },
                count: None,
            };
            let bindings = g.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("packed consumer"),
                entries: &[
                    binding(0, wgpu::BufferBindingType::Uniform, 32),
                    binding(1, wgpu::BufferBindingType::Storage { read_only: true }, input_bytes),
                    binding(2, wgpu::BufferBindingType::Storage { read_only: false }, result_bytes),
                ],
            });
            let desc = wgpu::PipelineLayoutDescriptor { label: Some("packed consumer"), bind_group_layouts: &[Some(&bindings)], immediate_size: 0 };
            let module =
                g.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("packed consumer"), source: wgpu::ShaderSource::Wgsl(shader.into()) });
            let pipeline = g.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("packed consumer"),
                layout: Some(&g.device.create_pipeline_layout(&desc)),
                module: &module,
                entry_point: Some("consume"),
                compilation_options: Default::default(),
                cache: None,
            });
            (pipeline, bindings)
        })
        .map_err(PackedError::Device)?;
        g.check_health().map_err(PackedError::Device)?;
        if generation(pipe)? != epoch {
            return Err(PackedError::StaleGeneration);
        }
        Ok(PackedConsumer { context: g, generation: epoch, layout, conversion, surface, input_bytes, pipeline, bindings, result_bytes })
    }

    /// Count active Y, U and V codes in three consecutive arrays of 1024 u32
    /// bins. The returned consumer works at both depths, including odd edges.
    pub fn packed_histogram(&self, format: PackedFormat) -> Result<PackedConsumer<'_>, PackedError> {
        self.packed_consumer(format, include_str!("../shaders/yuv_histogram.wgsl"), 3 * 1024 * 4)
    }

    /// Reserve before rendering. On Busy, retire an earlier ticket before
    /// retrying. Pass a job-local cancellation flag that stays set on abort.
    /// The caller retains responsibility for frame accounting and publication.
    pub fn submit_packed<'a>(
        &'a self,
        renderer: &Renderer,
        comp: ItemId,
        time: Tick,
        bg: [f32; 3],
        consumer: &PackedConsumer<'_>,
        cancel: &'a AtomicBool,
    ) -> Result<PackedSubmission<'a>, PackedError> {
        let g = self.context();
        active(g, cancel)?;
        if !std::ptr::eq(g, consumer.context) {
            return Err(PackedError::WrongContext);
        }
        let layout = consumer.layout;
        if !g.can_wait()
            || renderer.depth() != 0
            || renderer.opts.roi.is_some()
            || renderer.opts.scale != 1.0
            || !bg.into_iter().all(f32::is_finite)
            || walk::frame_size(renderer, comp, time) != Some((layout.w, layout.h))
        {
            return Err(PackedError::Unsupported);
        }
        let pipe = g.yuv_pipe().ok_or(PackedError::Unsupported)?;
        consumer.validate(pipe, cancel)?;
        let packer = if consumer.surface { pipe.surface_pipeline(&g.device, None).ok_or(PackedError::Unsupported)? } else { &pipe.pipe };
        // Deliver callbacks for abandoned work even when every slot is busy.
        g.poll_readbacks(wgpu::PollType::Poll).map_err(PackedError::Device)?;
        let target = Target::Compute(consumer.result_bytes);
        let (slot, cached) = Slot::reserve_for(&pipe.pool, consumer.input_bytes, target, false).ok_or(PackedError::Busy)?;
        let flight = self
            .within_memory(|| {
                consumer.validate(pipe, cancel)?;
                let mut e = Enc::new(g);
                let size = (layout.w, layout.h);
                let input = e
                    .without_downloads(|e| {
                        if consumer.surface {
                            surface::composite::render(e, pipe, renderer, comp, time, size, surface::composite::Output::Surface)
                        } else {
                            walk::render(e, renderer, comp, time).map(MovieInput::from)
                        }
                    })
                    .ok_or(PackedError::Unsupported)?;
                let img = &input.canvas;
                if e.take_missing()
                    || (img.width, img.height) != (layout.w, layout.h)
                    || renderer.vector_failure.is_some_and(|failure| failure.get().is_some())
                    || renderer.partial.is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    return Err(PackedError::Unsupported);
                }
                consumer.validate(pipe, cancel)?;
                let params = super::parameters(layout, bg, consumer.conversion);
                let extra = input.composite.as_ref();
                let pipeline = extra.map_or(packer, |c| &c.pipeline);
                let pixels = u64::from(layout.w) * u64::from(layout.h);
                let (stamp, work) = if consumer.surface && extra.is_none() {
                    let kernel = MovieKernel {
                        path: Path::DeviceSurface,
                        patch: Some(damage::Footprint::Yuv420 { codes: consumer.conversion.output().codes, interleaved: true, filter: None }),
                        input_size: size,
                        pipe: pipeline,
                        layout,
                        params,
                        size: consumer.input_bytes,
                        active: consumer.input_bytes,
                        loads: pixels,
                    };
                    damage::plan(crate::damage::Frame::for_canvas(&e, img), cached.as_ref(), &kernel)
                } else {
                    // A canvas stamp cannot describe a separately bound final layer.
                    (None, damage::Work::Full)
                };
                let mut buffers = Buffers::prepare(&g.device, consumer.input_bytes, params, cached, target).map_err(PackedError::Device)?;
                buffers.packed = stamp;
                let enc = match &work {
                    damage::Work::Hold => e.record(&[]),
                    damage::Work::Full => {
                        let dispatch = super::Dispatch { extent: layout, readers: 1, bgra: None };
                        super::record(&mut e, pipe, img, dispatch, &buffers.output, pipeline, extra)
                    }
                    damage::Work::Patch(patch) => {
                        // Only the packer sees the dispatch offset. The consumer always
                        // receives the canonical flags and reads the entire surface.
                        let output = super::Output {
                            storage: buffers.output.storage.clone(),
                            uniform: super::Output::uniform(&g.device, &patch.params),
                            params: patch.params,
                        };
                        let dispatch = super::Dispatch { extent: patch.extent, readers: 1, bgra: None };
                        super::record(&mut e, pipe, img, dispatch, &output, pipeline, None)
                    }
                };
                let result = consumer.record(enc, &buffers);
                let done = Arc::new(AtomicBool::new(false));
                let signal = Arc::clone(&done);
                let pin = Arc::clone(&slot.pin);
                enc.on_submitted_work_done(move || {
                    drop(pin);
                    signal.store(true, Ordering::Release);
                });
                consumer.validate(pipe, cancel)?;
                e.submit();
                if consumer.surface {
                    match work {
                        damage::Work::Full => pipe.device_packed(layout, consumer.input_bytes, extra),
                        damage::Work::Hold => pipe.held(Path::DeviceSurface, pixels),
                        damage::Work::Patch(p) => pipe.submitted(Path::DeviceSurface, p.writes, p.active, p.loads * 16, pixels, 0),
                    }
                }
                g.check_health().map_err(PackedError::Device)?;
                Ok(Flight { buffers, slot, result, done })
            })
            .map_err(PackedError::Frame)??;
        consumer.validate(pipe, cancel)?;
        Ok(PackedSubmission { context: g, cancel, flight: Some(flight), waiting_since: None })
    }
}

impl PackedConsumer<'_> {
    fn validate(&self, pipe: &YuvPipe, cancel: &AtomicBool) -> Result<(), PackedError> {
        active(self.context, cancel)?;
        if self.generation != generation(pipe)? {
            return Err(PackedError::StaleGeneration);
        }
        Ok(())
    }

    fn record(&self, enc: &mut wgpu::CommandEncoder, buffers: &Buffers) -> wgpu::Buffer {
        let device = &self.context.device;
        let result = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("packed consumer result"),
            size: self.result_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("packed consumer"),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buffers.output.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: buffers.output.storage.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: result.as_entire_binding() },
            ],
        });
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("packed consumer"), timestamp_writes: None });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        let (x, y) = self.layout.groups();
        pass.dispatch_workgroups(x, y, 1);
        result
    }
}

struct Flight {
    buffers: Buffers,
    slot: Slot,
    result: wgpu::Buffer,
    done: Arc<AtomicBool>,
}

/// Unique claim on a submitted picture. Drop discards both buffers without
/// recycling. wgpu retains submitted resources and the callback holds their
/// credit until GPU completion, even when this ticket has been abandoned.
#[must_use]
pub struct PackedSubmission<'a> {
    context: &'a GpuContext,
    cancel: &'a AtomicBool,
    flight: Option<Flight>,
    waiting_since: Option<Instant>,
}

impl PackedSubmission<'_> {
    /// Nonblocking. Poll again on None. The ordinary readback deadline starts
    /// on first poll. Success transfers the private result to the caller, who
    /// must account for it from then on. Errors permanently discard the ticket.
    pub fn try_finish(&mut self) -> Result<Option<wgpu::Buffer>, PackedError> {
        let flight = self.flight.take().ok_or(PackedError::AlreadyFinished)?;
        if !consumer_ready(self.context, self.cancel, flight.slot.generation, &flight.done, &mut self.waiting_since)? {
            self.flight = Some(flight);
            return Ok(None);
        }
        if !flight.slot.recycle(flight.buffers) {
            return Err(PackedError::StaleGeneration);
        }
        active(self.context, self.cancel)?;
        Ok(Some(flight.result))
    }
}

// Both consumers submit to the producer queue. A completion callback can
// run on device loss too, so fence visibility alone never authorises delivery.
fn consumer_ready(g: &GpuContext, cancel: &AtomicBool, epoch: u64, done: &AtomicBool, waiting_since: &mut Option<Instant>) -> Result<bool, PackedError> {
    active(g, cancel)?;
    let start = waiting_since.get_or_insert_with(Instant::now);
    g.poll_readbacks(wgpu::PollType::Poll).map_err(PackedError::Device)?;
    active(g, cancel)?;
    let pipe = g.yuv_pipe().ok_or(PackedError::Unsupported)?;
    if epoch != generation(pipe)? {
        return Err(PackedError::StaleGeneration);
    }
    if done.load(Ordering::Acquire) {
        return Ok(true);
    }
    if start.elapsed() >= crate::readback::TIMEOUT {
        g.device_failure_notifier()("packed consumer completion timed out".into());
        return Err(PackedError::TimedOut);
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
