//! Same-queue semiplanar handoff. No host mapping or external handle export.

use effectcraft_raster::yuv::surface::Format;

use super::{Arc, AtomicBool, Buffers, Enc, Gpu, GpuContext, ItemId, Layout, Ordering, PackedError, Renderer, Slot, Target, Tick, active, generation, walk};
use crate::yuv::{Dispatch, parameters, record, surface};

/// One tightly packed limited-range BT.709 frame. Y is followed immediately by
/// interleaved UV. Rows have width bytes for NV12 and twice that for P010LE.
/// Dropping an unused ticket releases its reservation after the producer finishes.
#[must_use]
pub struct DeviceSurfaceSubmission<'a> {
    context: &'a GpuContext,
    cancel: &'a AtomicBool,
    size: (u32, u32),
    format: Format,
    fused: bool,
    slot: Slot,
    buffer: wgpu::Buffer,
}

impl Gpu {
    /// Pack a native-size frame directly into device storage. Eligible final
    /// layers are composited by the packing shader. A walk requiring downloads
    /// declines the request so the caller can select another route.
    pub fn submit_device_surface<'a>(
        &'a self,
        renderer: &Renderer,
        comp: ItemId,
        time: Tick,
        bg: [f32; 3],
        format: Format,
        cancel: &'a AtomicBool,
    ) -> Result<DeviceSurfaceSubmission<'a>, PackedError> {
        let g = self.context();
        active(g, cancel)?;
        if !g.can_wait() || renderer.depth() != 0 || renderer.opts.roi.is_some() || renderer.opts.scale != 1.0 || !bg.into_iter().all(f32::is_finite) {
            return Err(PackedError::Unsupported);
        }
        let size = walk::frame_size(renderer, comp, time).ok_or(PackedError::Unsupported)?;
        let mode = surface::conversion(format);
        let limits = g.device.limits();
        let layout = Layout::new(size.0, size.1, mode.output(), &limits).ok_or(PackedError::Unsupported)?.movie();
        let bytes = layout.surface_bytes().ok_or(PackedError::Unsupported)?;
        if !g.fits(size.0, size.1) || bytes + 32 > crate::yuv::POOL_BYTES || layout.composite_groups(true).0 > limits.max_compute_workgroups_per_dimension {
            return Err(PackedError::Unsupported);
        }
        let pipe = g.yuv_pipe().ok_or(PackedError::Unsupported)?;
        let packer = pipe.surface_pipeline(&g.device, None).ok_or(PackedError::Unsupported)?;
        // Deliver pending completion callbacks before applying bounded backpressure.
        g.poll_readbacks(wgpu::PollType::Poll).map_err(PackedError::Device)?;
        let target = Target::Compute(0);
        let (slot, cached) = Slot::reserve_for(&pipe.pool, bytes, target, false).ok_or(PackedError::Busy)?;
        let ticket = self
            .within_memory(|| {
                let mut e = Enc::new(g);
                let input = e
                    .without_downloads(|e| surface::composite::render(e, pipe, renderer, comp, time, size, surface::composite::Output::Surface))
                    .ok_or(PackedError::Unsupported)?;
                if e.take_missing()
                    || (input.canvas.width, input.canvas.height) != size
                    || renderer.vector_failure.is_some_and(|failure| failure.get().is_some())
                    || renderer.partial.is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    return Err(PackedError::Unsupported);
                }
                let extra = input.composite.as_ref();
                let pipeline = extra.map_or(packer, |c| &c.pipeline);
                let buffers = Buffers::prepare(&g.device, bytes, parameters(layout, bg, mode), cached, target).map_err(PackedError::Device)?;
                let dispatch = Dispatch { extent: layout, readers: 0, bgra: None };
                let enc = record(&mut e, pipe, &input.canvas, dispatch, &buffers.output, pipeline, extra);
                let pin = Arc::clone(&slot.pin);
                enc.on_submitted_work_done(move || drop(pin));
                let ticket = DeviceSurfaceSubmission { context: g, cancel, size, format, fused: extra.is_some(), slot, buffer: buffers.output.storage };
                ticket.validate()?;
                e.submit();
                pipe.device_packed(layout, bytes, extra);
                Ok::<_, PackedError>(ticket)
            })
            .map_err(PackedError::Frame)??;
        ticket.validate()?;
        Ok(ticket)
    }
}

impl<'a> DeviceSurfaceSubmission<'a> {
    /// Whether the final layer was composited in the packing dispatch.
    pub fn fused(&self) -> bool {
        self.fused
    }

    fn validate(&self) -> Result<(), PackedError> {
        active(self.context, self.cancel)?;
        let pipe = self.context.yuv_pipe().ok_or(PackedError::Unsupported)?;
        if self.slot.generation != generation(pipe)? {
            return Err(PackedError::StaleGeneration);
        }
        Ok(())
    }

    /// Record one trusted in-process consumer pass against the producer's
    /// storage. Use only the supplied encoder and do not retain the input.
    /// Success means queued, not completed. The consumer owns completion
    /// checks for its result. Prefer [`Self::consume_fenced`] for delivery
    /// outside the queue. This does not provide a native encoder handle.
    pub fn consume<T>(
        self,
        gpu: &Gpu,
        size: (u32, u32),
        format: Format,
        record_pass: impl FnOnce(&wgpu::Device, &mut wgpu::CommandEncoder, &wgpu::Buffer) -> T,
    ) -> Result<T, PackedError> {
        self.queue_pass(gpu, size, format, record_pass, None)
    }

    /// Like [`Self::consume`], but withhold the result until the last queue
    /// read completes. The producer and consumer use the same ordered queue.
    /// This fence cannot signal completion of work on another API or process.
    pub fn consume_fenced<T>(
        self,
        gpu: &Gpu,
        size: (u32, u32),
        format: Format,
        record_pass: impl FnOnce(&wgpu::Device, &mut wgpu::CommandEncoder, &wgpu::Buffer) -> T,
    ) -> Result<DeviceSurfaceFence<'a, T>, PackedError> {
        let context = self.context;
        let cancel = self.cancel;
        let epoch = self.slot.generation;
        let done = Arc::new(AtomicBool::new(false));
        let result = self.queue_pass(gpu, size, format, record_pass, Some(Arc::clone(&done)))?;
        Ok(DeviceSurfaceFence { context, cancel, epoch, done, result: Some(result), waiting_since: None })
    }

    fn queue_pass<T>(
        self,
        gpu: &Gpu,
        size: (u32, u32),
        format: Format,
        record_pass: impl FnOnce(&wgpu::Device, &mut wgpu::CommandEncoder, &wgpu::Buffer) -> T,
        signal: Option<Arc<AtomicBool>>,
    ) -> Result<T, PackedError> {
        let g = gpu.context();
        if !std::ptr::eq(g, self.context) {
            return Err(PackedError::WrongContext);
        }
        if size != self.size || format != self.format {
            return Err(PackedError::Unsupported);
        }
        self.validate()?;
        gpu.within_memory(|| {
            let mut enc = g.device.create_command_encoder(&Default::default());
            let result = record_pass(&g.device, &mut enc, &self.buffer);
            self.validate()?;
            // Keep the producer's budget charged through the last queue read.
            // Never recycle a buffer exposed to an external recording callback.
            let pin = Arc::clone(&self.slot.pin);
            let storage = self.buffer.clone();
            enc.on_submitted_work_done(move || {
                drop((pin, storage));
                if let Some(done) = signal {
                    done.store(true, Ordering::Release);
                }
            });
            g.submit_counted(enc, 1);
            active(g, self.cancel)?;
            Ok(result)
        })
        .map_err(PackedError::Frame)?
    }
}

/// Single delivery of a trusted same-queue consumer result. Dropping this
/// ticket discards the result. The queue callback independently retains the
/// producer storage and its budget credit until the last read completes.
#[must_use]
pub struct DeviceSurfaceFence<'a, T> {
    context: &'a GpuContext,
    cancel: &'a AtomicBool,
    epoch: u64,
    done: Arc<AtomicBool>,
    result: Option<T>,
    waiting_since: Option<super::Instant>,
}

impl<T> DeviceSurfaceFence<'_, T> {
    /// Nonblocking. Poll again on `Ok(None)`. The deadline starts on first
    /// poll. Delivery and all errors permanently consume the ticket.
    pub fn try_finish(&mut self) -> Result<Option<T>, PackedError> {
        let result = self.result.take().ok_or(PackedError::AlreadyFinished)?;
        if !super::consumer_ready(self.context, self.cancel, self.epoch, &self.done, &mut self.waiting_since)? {
            self.result = Some(result);
            return Ok(None);
        }
        active(self.context, self.cancel)?;
        Ok(Some(result))
    }
}
