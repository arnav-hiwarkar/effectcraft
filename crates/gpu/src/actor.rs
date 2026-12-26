//! Opt-in native analysis of packed 4:2:0 frames on a dedicated headless device.
//! Submit up to three frames, then consume or drop a result before admitting
//! another. No device, borrowed renderer, or GPU buffer crosses the public API.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use effectcraft_project::{ItemId, Project};
use effectcraft_raster::yuv::Yuv420;
use effectcraft_render::{ExprHost, FootageSource, RenderOpts};
use effectcraft_time::Tick;

use crate::{GpuContext, PackedError, PackedFormat};

mod owner;

#[cfg(test)]
mod tests;

/// Immutable inputs shared across restarts. Providers run on the owner and
/// must not wait on this actor. Supply the same expression host as the render.
#[derive(Clone)]
pub struct HistogramSource {
    pub project: Arc<Project>,
    pub comp: ItemId,
    pub footage: Arc<dyn FootageSource>,
    pub expressions: Option<Arc<dyn ExprHost>>,
    pub options: RenderOpts,
    pub conversion: Yuv420,
}

impl HistogramSource {
    /// Stream a sequence in input order, overlapping the caller's analysis
    /// with later submissions. A visitor error abandons the remaining tickets
    /// and drains the device. Already visited frames are not rolled back.
    pub fn for_each_histogram(
        &self,
        frames: impl IntoIterator<Item = (Tick, [f32; 3])>,
        limit: usize,
        mut visit: impl FnMut(&Histogram) -> Result<(), PackedError>,
    ) -> Result<(), PackedError> {
        let actor = GpuActor::start(self.clone(), limit)?;
        let mut queued = VecDeque::<Ticket>::with_capacity(limit);
        for (time, background) in frames {
            if queued.len() == limit && let Some(ticket) = queued.pop_front() {
                visit(&ticket.wait()?)?;
            }
            queued.push_back(actor.try_histogram(time, background)?);
        }
        for ticket in queued {
            visit(&ticket.wait()?)?;
        }
        actor.finish()
    }

    fn format(&self) -> Result<PackedFormat, PackedError> {
        let comp = self.project.comp(self.comp).ok_or(PackedError::Unsupported)?;
        if self.options.roi.is_some() || self.options.scale != 1.0 {
            return Err(PackedError::Unsupported);
        }
        Ok(PackedFormat { width: comp.width, height: comp.height, conversion: self.conversion })
    }
}

/// Times are measured from admission, excluding device startup and caller wait
/// after the owner observed map completion.
#[derive(Debug)]
pub struct Histogram {
    pub generation: u64,
    pub time: Tick,
    pub background: [f32; 3],
    pub format: PackedFormat,
    pub queue_delay: Duration,
    pub submitted_after: Duration,
    pub completed_after: Duration,
    bins: Vec<u32>,
    _credit: Arc<Credit>,
}

impl Histogram {
    /// Y, U, V in code order. At eight bits the unused high bins are zero.
    pub fn planes(&self) -> [&[u32]; 3] {
        let (y, chroma) = self.bins.split_at(1024);
        let (u, v) = chroma.split_at(1024);
        [y, u, v]
    }
}

// A single reservation covers command, fence, map, reply and returned bins.
// A dropped ticket cannot reclaim the owner's half of an outstanding job.
#[derive(Debug)]
struct Credit {
    used: Arc<AtomicUsize>,
    cancelled: AtomicBool,
}

impl Credit {
    fn reserve(used: &Arc<AtomicUsize>, limit: usize) -> Result<Arc<Self>, PackedError> {
        used.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < limit).then_some(n + 1)).map_err(|_| PackedError::Busy)?;
        Ok(Arc::new(Self { used: used.clone(), cancelled: AtomicBool::new(false) }))
    }
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.used.fetch_sub(1, Ordering::AcqRel);
    }
}

enum Status {
    // Only check_health (the readback registry) runs off-owner. The owner
    // removes this reference before exiting, including on an unwind.
    Live(Arc<GpuContext>),
    Drained,
    Failed(String),
    Stale,
}

struct Generation {
    id: u64,
    status: Mutex<Status>,
}

impl Generation {
    fn check(&self) -> Result<(), PackedError> {
        match &*self.status.lock().unwrap_or_else(PoisonError::into_inner) {
            Status::Live(context) => context.check_health().map_err(PackedError::Device),
            Status::Drained => Ok(()),
            Status::Failed(reason) => Err(PackedError::Device(reason.clone())),
            Status::Stale => Err(PackedError::StaleGeneration),
        }
    }

    fn set(&self, status: Status) {
        let mut current = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*current, Status::Stale) {
            let old = std::mem::replace(&mut *current, status);
            drop(current);
            drop(old);
        }
    }
}

type Reply = Result<Histogram, PackedError>;

struct Request {
    time: Tick,
    background: [f32; 3],
    admitted: Instant,
    credit: Arc<Credit>,
    reply: SyncSender<Reply>,
}

impl Request {
    fn complete(self, result: Reply) {
        // The ticket still owns a credit. Release the owner's share before
        // waking its reader so dropping the result immediately admits a new job.
        drop(self.credit);
        let _ = self.reply.try_send(result);
    }
}

/// A private, one-result fence. Dropping it requests cancellation. The owner
/// keeps driving work that was already submitted.
#[must_use]
pub struct Ticket {
    generation: Arc<Generation>,
    credit: Arc<Credit>,
    reply: Receiver<Reply>,
}

impl Ticket {
    pub fn cancel(&self) {
        self.credit.cancelled.store(true, Ordering::Release);
    }

    /// Wait on the caller thread only. Even an unread success is invalidated
    /// by a device loss or explicit restart before collection.
    pub fn wait(self) -> Result<Histogram, PackedError> {
        let result = self.reply.recv();
        self.generation.check()?;
        if self.credit.cancelled.load(Ordering::Acquire) {
            return Err(PackedError::Cancelled);
        }
        result.map_err(|_| PackedError::Device("GPU owner disconnected".into()))?
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Worker {
    tx: SyncSender<Request>,
    handle: JoinHandle<Result<(), PackedError>>,
}

/// One dedicated queue and packed histogram pipeline. Existing render/export
/// paths are unchanged. A refused frame remains the caller's responsibility.
pub struct GpuActor {
    source: HistogramSource,
    limit: usize,
    used: Arc<AtomicUsize>,
    generation: Arc<Generation>,
    worker: Option<Worker>,
}

impl GpuActor {
    /// Wait for adapter and pipeline creation. Choose 1..=3 credits. The
    /// existing packed pool can separately refuse an oversized live set.
    pub fn start(source: HistogramSource, limit: usize) -> Result<Self, PackedError> {
        if !(1..=3).contains(&limit) {
            return Err(PackedError::Unsupported);
        }
        let mut actor = Self {
            source,
            limit,
            used: Arc::default(),
            generation: Arc::new(Generation { id: 1, status: Mutex::new(Status::Drained) }),
            worker: None,
        };
        actor.launch()?;
        Ok(actor)
    }

    fn launch(&mut self) -> Result<(), PackedError> {
        let format = self.source.format()?;
        let source = self.source.clone();
        let generation = self.generation.clone();
        let (tx, rx) = mpsc::sync_channel(self.limit);
        let (ready, started) = mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("gpu-histogram".into())
            .spawn(move || owner::run(source, format, generation, rx, ready))
            .map_err(|e| PackedError::Device(format!("starting GPU owner: {e}")))?;
        if started.recv().is_err() {
            return handle.join().unwrap_or_else(|_| Err(PackedError::Device("GPU owner failed during startup".into())));
        }
        self.worker = Some(Worker { tx, handle });
        Ok(())
    }

    /// Includes queued and running requests, unread replies and held results.
    pub fn outstanding(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    /// Never waits for the owner or for a reader. On Busy, consume or drop
    /// earlier results before retrying.
    pub fn try_histogram(&self, time: Tick, background: [f32; 3]) -> Result<Ticket, PackedError> {
        let worker = self.worker.as_ref().ok_or(PackedError::StaleGeneration)?;
        self.generation.check()?;
        if !background.into_iter().all(f32::is_finite) {
            return Err(PackedError::Unsupported);
        }
        let credit = Credit::reserve(&self.used, self.limit)?;
        let (reply, rx) = mpsc::sync_channel(1);
        let request = Request { time, background, admitted: Instant::now(), credit: credit.clone(), reply };
        worker.tx.try_send(request).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => PackedError::Busy,
            mpsc::TrySendError::Disconnected(_) => PackedError::Device("GPU owner disconnected".into()),
        })?;
        Ok(Ticket { generation: self.generation.clone(), credit, reply: rx })
    }

    /// Refuse old tickets, join the old owner, then create a fresh device.
    /// Never replay a frame. Retained old results still count against capacity.
    /// Failed startup leaves submissions disabled until another restart.
    pub fn restart(&mut self) -> Result<(), PackedError> {
        let id = self.generation.id.checked_add(1).ok_or(PackedError::StaleGeneration)?;
        self.generation.set(Status::Stale);
        let _ = self.join();
        self.generation = Arc::new(Generation { id, status: Mutex::new(Status::Drained) });
        self.launch()
    }

    /// Drain accepted requests, leaving their tickets readable.
    pub fn finish(mut self) -> Result<(), PackedError> {
        self.join()
    }

    fn join(&mut self) -> Result<(), PackedError> {
        let Some(Worker { tx, handle }) = self.worker.take() else { return Err(PackedError::StaleGeneration) };
        drop(tx);
        handle.join().map_err(|_| PackedError::Device("GPU owner panicked".into()))?
    }
}

impl Drop for GpuActor {
    fn drop(&mut self) {
        let _ = self.join();
    }
}
