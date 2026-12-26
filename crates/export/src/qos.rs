//! Native admission for one shared, serial stage. Share a scheduler among
//! producers. Queue only descriptors, and allocate after a successful grant.
//! A worker owns one shard through drain and competes again for its next one.
//! No worker code or waits for credits run under the scheduler lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::credits::{self, Permit, Stage};

static FOREGROUND: AtomicUsize = AtomicUsize::new(0);

/// Keep this registration through the last foreground consumer. Nested
/// exports and jobs on different threads can finish in any order.
#[must_use]
pub struct Foreground(&'static AtomicUsize);

impl Foreground {
    fn register(count: &'static AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count)
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Register foreground work outside a scheduler, including existing exports.
pub fn foreground() -> Foreground {
    Foreground::register(&FOREGROUND)
}

/// Snapshot for idle workers. Recheck at each shard boundary.
pub fn foreground_active() -> bool {
    FOREGROUND.load(Ordering::Acquire) != 0
}

/// In descending order of priority.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Qos {
    Foreground,
    Preview,
    Speculative,
    Background,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    EmptyCharge,
    Duplicate,
    Full,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Blocked {
    Empty,
    Draining,
    ForegroundActive,
    NoCredit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cancel {
    Removed,
    Draining,
    Unknown,
}

// Include the running shard so a continuation never loses its slot.
const CAPACITY: usize = 64;
const AGE_AFTER: u8 = 8;

#[derive(Clone, Copy)]
struct Request {
    id: u64,
    class: Qos,
    bytes: usize,
    waited: u8,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Request>,
    running: Option<u64>,
    cancelled: bool,
    // Only a regular grant can open a turn for old work. Foreground
    // arriving during a lower shard gets the next boundary.
    last_regular: Option<Qos>,
}

impl Queue {
    fn select(&self, mut acquire: impl FnMut(usize) -> Option<Permit>, demand: &AtomicUsize) -> Result<(usize, Permit, bool), Blocked> {
        if self.running.is_some() {
            return Err(Blocked::Draining);
        }
        let top = self.waiting.iter().map(|r| r.class).min().ok_or(Blocked::Empty)?;
        if top != Qos::Foreground && demand.load(Ordering::Acquire) != 0 {
            return Err(Blocked::ForegroundActive);
        }

        // Try the oldest eligible exception first, skipping charges that
        // don't fit. No second exception until priority service resumes.
        // A refused preview may stay at the head while smaller speculative
        // shards run. Those grants must still age eligible background work.
        let can_age = self.last_regular.is_some_and(|last| top != Qos::Foreground || last == Qos::Foreground);
        let aged = |r: &Request| can_age && r.class > top && r.waited >= AGE_AFTER;
        let older = self.waiting.iter().enumerate().filter(|(_, r)| aged(r));
        // Preserve foreground headroom. Otherwise an oversized preview
        // must not stall smaller work indefinitely on an idle machine.
        let classes: &[Qos] = if top == Qos::Foreground { &[Qos::Foreground] } else { &[Qos::Preview, Qos::Speculative, Qos::Background] };
        let normal = classes.iter().flat_map(|&class| self.waiting.iter().enumerate().filter(move |(_, r)| r.class == class && !aged(r)));
        for (index, request) in older.chain(normal) {
            if let Some(permit) = acquire(request.bytes) {
                // A foreground registration may have raced the credit call.
                // Return the entire reservation without disturbing queue order.
                if top != Qos::Foreground && demand.load(Ordering::Acquire) != 0 {
                    return Err(Blocked::ForegroundActive);
                }
                return Ok((index, permit, aged(request)));
            }
        }
        Err(Blocked::NoCredit)
    }
}

/// A bounded queue for a single stage. Callers own job data and assign
/// unique live IDs. Keep one shared scheduler for the contested resource.
pub struct Scheduler {
    stage: Stage,
    queue: Mutex<Queue>,
}

impl Scheduler {
    pub fn new(stage: Stage) -> Self {
        Self { stage, queue: Mutex::new(Queue::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Submit before allocating shard storage. Leave one descriptor for
    /// a foreground arrival even under sustained lower-priority demand.
    pub fn enqueue(&self, id: u64, class: Qos, bytes: usize) -> Result<(), Refusal> {
        if bytes == 0 {
            return Err(Refusal::EmptyCharge);
        }
        let mut queue = self.lock();
        if queue.running == Some(id) || queue.waiting.iter().any(|r| r.id == id) {
            return Err(Refusal::Duplicate);
        }
        let occupied = queue.waiting.len() + usize::from(queue.running.is_some());
        if occupied >= CAPACITY - usize::from(class != Qos::Foreground) {
            return Err(Refusal::Full);
        }
        queue.waiting.push_back(Request { id, class, bytes, waited: 0 });
        Ok(())
    }

    /// Cancel queued work immediately. A running consumer must still
    /// drain before its charge can be returned. Suppress its continuation.
    pub fn cancel(&self, id: u64) -> Cancel {
        let mut queue = self.lock();
        if queue.running == Some(id) {
            queue.cancelled = true;
            Cancel::Draining
        } else if let Some(index) = queue.waiting.iter().position(|r| r.id == id) {
            queue.waiting.remove(index);
            Cancel::Removed
        } else {
            Cancel::Unknown
        }
    }

    /// Admit at most one shard. On refusal no request loses its place.
    /// Retry after a state or credit change, or cancel an oversized request.
    /// A blocked foreground class keeps its headroom even on credit denial.
    pub fn try_dispatch(&self) -> Result<Shard<'_>, Blocked> {
        self.dispatch_with(&FOREGROUND, |bytes| credits::try_acquire(self.stage, bytes))
    }

    fn dispatch_with(&self, demand: &'static AtomicUsize, acquire: impl FnMut(usize) -> Option<Permit>) -> Result<Shard<'_>, Blocked> {
        let mut queue = self.lock();
        let (index, permit, aged) = queue.select(acquire, demand)?;
        let request = queue.waiting.remove(index).ok_or(Blocked::Empty)?;
        for other in &mut queue.waiting {
            other.waited = other.waited.saturating_add(1);
        }
        queue.last_regular = (!aged).then_some(request.class);
        queue.running = Some(request.id);
        queue.cancelled = false;
        let registration = (request.class == Qos::Foreground).then(|| Foreground::register(demand));
        Ok(Shard { scheduler: self, request, aged, reservation: Some((permit, registration)) })
    }
}

/// A grant for exactly one shard. Drop on completion or error after all
/// consumers retire. Dropping never submits another shard.
#[must_use]
pub struct Shard<'a> {
    scheduler: &'a Scheduler,
    request: Request,
    aged: bool,
    reservation: Option<(Permit, Option<Foreground>)>,
}

impl Shard<'_> {
    pub fn id(&self) -> u64 {
        self.request.id
    }

    pub fn class(&self) -> Qos {
        self.request.class
    }

    pub fn bytes(&self) -> usize {
        self.request.bytes
    }

    /// Whether this grant consumed the single aging exception.
    pub fn aged(&self) -> bool {
        self.aged
    }

    pub fn cancelled(&self) -> bool {
        self.scheduler.lock().cancelled
    }

    /// After drain, yield the resource and put the next equal-sized shard
    /// at the tail. Returns false if cancellation won the race.
    #[must_use]
    pub fn requeue(mut self) -> bool {
        self.retire(true)
    }

    fn retire(&mut self, again: bool) -> bool {
        let Some(reservation) = self.reservation.take() else {
            return false;
        };
        drop(reservation);
        let mut queue = self.scheduler.lock();
        queue.running = None;
        if again && !queue.cancelled {
            queue.waiting.push_back(Request { waited: 0, ..self.request });
            return true;
        }
        false
    }
}

impl Drop for Shard<'_> {
    fn drop(&mut self) {
        self.retire(false);
    }
}

#[cfg(test)]
mod tests;
