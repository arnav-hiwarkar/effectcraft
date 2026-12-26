use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use effectcraft_render::Renderer;

use super::{Generation, Histogram, HistogramSource, Request, Status};
use crate::{Gpu, PackedConsumer, PackedError, PackedFormat, PackedSubmission};

const BYTES: usize = 3 * 1024 * size_of::<u32>();
const POLL_INTERVAL: Duration = Duration::from_millis(1);

pub(super) fn run(
    source: HistogramSource,
    format: PackedFormat,
    generation: Arc<Generation>,
    requests: Receiver<Request>,
    ready: SyncSender<()>,
) -> Result<(), PackedError> {
    let gpu = Gpu::try_headless().map_err(PackedError::Device)?;
    let consumer = gpu.packed_histogram(format)?;
    // PackedSubmission borrows this flag. Setting it would abandon the fence
    // early. Check each job's own cancellation before dispatch and after the
    // fence instead, so even abandoned requests run to completion.
    let drain = AtomicBool::new(false);
    let owner = Owner { gpu: &gpu, consumer, drain: &drain, generation: &generation, source, format };
    let mut pending = Vec::new();
    generation.set(Status::Live(gpu.ctx.clone()));
    ready.try_send(()).map_err(|_| PackedError::Cancelled)?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.serve(&requests, &mut pending)))
        .unwrap_or_else(|_| Err(PackedError::Device("GPU owner panicked".into())));
    // Publish the failure before disconnecting queued and in-flight senders.
    match &result {
        Ok(()) => generation.set(Status::Drained),
        Err(e) => generation.set(Status::Failed(format!("{e:?}"))),
    }
    result
}

struct Owner<'g> {
    gpu: &'g Gpu,
    consumer: PackedConsumer<'g>,
    drain: &'g AtomicBool,
    generation: &'g Generation,
    source: HistogramSource,
    format: PackedFormat,
}

enum Phase<'g> {
    Computing(PackedSubmission<'g>),
    Mapping(Receiver<Result<Vec<u8>, String>>),
}

struct Pending<'g> {
    request: Request,
    phase: Phase<'g>,
    queue_delay: Duration,
    submitted_after: Duration,
}

impl<'g> Owner<'g> {
    fn serve(&self, requests: &Receiver<Request>, pending: &mut Vec<Pending<'g>>) -> Result<(), PackedError> {
        let mut closing = false;
        loop {
            // Always poll before accepting another job, including the very
            // first turn after submit (arms the packed fence's deadline).
            self.advance(pending)?;
            if closing {
                if pending.is_empty() {
                    return self.gpu.context().check_health().map_err(PackedError::Device);
                }
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
            let next = if pending.is_empty() {
                requests.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                requests.recv_timeout(POLL_INTERVAL)
            };
            match next {
                Ok(request) => self.dispatch(request, pending)?,
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => closing = true,
            }
        }
    }

    fn dispatch(&self, request: Request, pending: &mut Vec<Pending<'g>>) -> Result<(), PackedError> {
        let queue_delay = request.admitted.elapsed();
        if request.credit.cancelled.load(Ordering::Acquire) || self.source.footage.called_off() {
            request.complete(Err(PackedError::Cancelled));
            return Ok(());
        }
        if let Err(error) = self.generation.check() {
            request.complete(Err(error));
            return self.gpu.context().check_health().map_err(PackedError::Device);
        }
        let failure = OnceLock::new();
        let partial = AtomicBool::new(false);
        let mut renderer = Renderer::new(&self.source.project, self.source.footage.as_ref(), self.source.options);
        renderer.expr = self.source.expressions.as_deref();
        renderer.vector_failure = Some(&failure);
        renderer.partial = Some(&partial);
        let submission = self.gpu.submit_packed(&renderer, self.source.comp, request.time, request.background, &self.consumer, self.drain);
        let submitted_after = request.admitted.elapsed();
        self.gpu.context().pool_frame_end();
        match submission {
            Ok(ticket) => {
                if self.source.footage.called_off() {
                    request.credit.cancelled.store(true, Ordering::Release);
                }
                pending.push(Pending { request, phase: Phase::Computing(ticket), queue_delay, submitted_after });
            }
            Err(error @ (PackedError::Unsupported | PackedError::Busy)) => {
                // The walk may have flushed a partial command batch before
                // declining. Only release this credit after that work drains.
                if error == PackedError::Unsupported {
                    self.gpu
                        .context()
                        .poll_readbacks(wgpu::PollType::Wait { submission_index: None, timeout: Some(crate::readback::TIMEOUT) })
                        .map_err(PackedError::Device)?;
                }
                request.complete(Err(error));
            }
            Err(error) => {
                // This request is still local, outside the pending list. A
                // scoped allocation/validation error can leave check_health
                // successful, so publish its cause before the sender drops.
                self.generation.set(Status::Failed(format!("{error:?}")));
                return Err(error);
            }
        }
        Ok(())
    }

    fn advance(&self, pending: &mut Vec<Pending<'g>>) -> Result<(), PackedError> {
        if pending.iter().any(|job| matches!(job.phase, Phase::Mapping(_))) {
            self.gpu.context().poll_readbacks(wgpu::PollType::Poll).map_err(PackedError::Device)?;
        }
        for index in (0..pending.len()).rev() {
            let job = &mut pending[index];
            let result = match &mut job.phase {
                Phase::Computing(ticket) => {
                    let Some(buffer) = ticket.try_finish()? else { continue };
                    if !job.request.credit.cancelled.load(Ordering::Acquire) && self.generation.check().is_ok() {
                        job.phase = Phase::Mapping(map_histogram(self.gpu, &buffer)?);
                        continue;
                    }
                    Err(PackedError::Cancelled)
                }
                Phase::Mapping(rx) => match rx.try_recv() {
                    Ok(bytes) => bytes.map_err(PackedError::Device),
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => return Err(PackedError::Device("histogram map disconnected".into())),
                },
            };
            self.gpu.context().check_health().map_err(PackedError::Device)?;
            let job = pending.swap_remove(index);
            let reply = result.and_then(|bytes| self.histogram(&job, bytes));
            job.request.complete(reply);
        }
        Ok(())
    }

    fn histogram(&self, job: &Pending<'_>, bytes: Vec<u8>) -> Result<Histogram, PackedError> {
        self.generation.check()?;
        if job.request.credit.cancelled.load(Ordering::Acquire) {
            return Err(PackedError::Cancelled);
        }
        if bytes.len() != BYTES {
            return Err(PackedError::Device("wrong packed histogram size".into()));
        }
        let bins = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        Ok(Histogram {
            generation: self.generation.id,
            time: job.request.time,
            background: job.request.background,
            format: self.format,
            queue_delay: job.queue_delay,
            submitted_after: job.submitted_after,
            completed_after: job.request.admitted.elapsed(),
            bins,
            _credit: job.request.credit.clone(),
        })
    }
}

fn map_histogram(gpu: &Gpu, result: &wgpu::Buffer) -> Result<Receiver<Result<Vec<u8>, String>>, PackedError> {
    let context = gpu.context();
    let staging = gpu
        .within_memory(|| {
            let staging = gpu.device().create_buffer(&wgpu::BufferDescriptor {
                label: Some("packed histogram readback"),
                size: BYTES as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device().create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(result, 0, &staging, 0, BYTES as u64);
            context.submit_counted(encoder, 0);
            staging
        })
        .map_err(PackedError::Frame)?;
    let (tx, rx) = mpsc::sync_channel(1);
    context.transfers.count(false, BYTES);
    context.map_readback(&staging, BYTES, BYTES, 1, move |bytes| {
        let _ = tx.try_send(bytes);
    });
    Ok(rx)
}
