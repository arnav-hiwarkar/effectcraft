//! The protocol id outlives a failed job. Nothing else should have to.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::queue::Queue;

pub struct JobSlot<T> {
    pub id: u64,
    live: Option<T>,
}

impl<T> JobSlot<T> {
    pub fn new(id: u64, job: T) -> Self {
        Self { id, live: Some(job) }
    }

    /// Ignore requests already in flight for a failed job. Drop all its
    /// resources before the caller writes a potentially blocking error reply.
    pub fn run<R, E>(&mut self, work: impl FnOnce(&mut T) -> Result<R, E>) -> Option<Result<R, E>> {
        let result = work(self.live.as_mut()?);
        if result.is_err() {
            self.live = None;
        }
        Some(result)
    }

    pub fn end(slot: &mut Option<Self>, id: u64) {
        drop(slot.take_if(|job| job.id == id));
    }
}

/// A synchronous callback for the current submission can arrive alongside all
/// delayed pictures. The first failure invalidates the whole unpublished batch.
pub struct Callbacks<T> {
    limit: usize,
    stopped: AtomicBool,
    batch: Mutex<Result<Vec<T>, String>>,
}

impl<T> Callbacks<T> {
    pub fn new(queue: Queue) -> Self {
        Self { limit: queue.delay() as usize + 1, stopped: AtomicBool::new(false), batch: Mutex::new(Ok(Vec::new())) }
    }

    pub fn record(&self, read: impl FnOnce() -> Result<T, String>) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        // Read the sample outside the lock. Cancellation or a different
        // callback can terminate the batch while the copy is in progress.
        let output = read();
        let mut batch = self.batch.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(packets) = &mut *batch else { return };
        let reason = match output {
            Ok(packet) if packets.len() < self.limit => {
                packets.push(packet);
                return;
            }
            Ok(_) => "VideoToolbox callback queue exceeded the submission window".into(),
            Err(reason) => reason,
        };
        *batch = Err(reason);
        self.stopped.store(true, Ordering::Release);
    }

    pub fn discard(&self) {
        self.record(|| Err("VideoToolbox session ended".into()));
    }

    pub fn check(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return self.take().map(|_| ());
        }
        Ok(())
    }

    // Used only to plan completion. check() precedes every wait, and
    // take() always reports the original failure even if no packets remain.
    pub fn ready(&self) -> u64 {
        self.batch.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, |packets| packets.len() as u64)
    }

    pub fn take(&self) -> Result<Vec<T>, String> {
        self.batch.lock().unwrap_or_else(PoisonError::into_inner).as_mut().map(std::mem::take).map_err(|reason| reason.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn full_callback_window_drains_but_an_extra_packet_poisons_the_batch() {
        let auto = Queue::parse(Some("auto")).unwrap().for_picture(3840 * 2160 * 3).unwrap();
        for queue in [Queue::Legacy, auto].into_iter().chain((1..=8).map(Queue::Fixed)) {
            let callbacks = Callbacks::new(queue);
            for i in 0..=queue.delay() {
                callbacks.record(|| Ok(i));
            }
            assert_eq!(callbacks.ready(), queue.delay() + 1);
            assert_eq!(callbacks.take().unwrap(), (0..=queue.delay()).collect::<Vec<_>>());
            for i in 0..=queue.delay() + 1 {
                callbacks.record(|| Ok(i));
            }
            assert!(callbacks.check().is_err());
            assert!(callbacks.take().is_err());
        }
    }

    #[test]
    fn delayed_failure_releases_the_prefix_and_survives_late_success() {
        let callbacks = Callbacks::new(Queue::Fixed(2));
        let packet = Arc::new(42);
        let pending = Arc::downgrade(&packet);
        callbacks.record(|| Ok(packet));
        assert!(pending.upgrade().is_some());
        callbacks.record(|| Err("dropped picture".into()));
        assert!(pending.upgrade().is_none());
        callbacks.record(|| panic!("copied a later sample after failure"));
        callbacks.discard();
        assert_eq!(callbacks.check().unwrap_err(), "dropped picture");
        assert_eq!(callbacks.take().unwrap_err(), "dropped picture");
    }

    #[test]
    fn cancellation_during_a_sample_copy_cannot_repopulate_the_queue() {
        let callbacks = Callbacks::new(Queue::Fixed(2));
        let packet = Arc::new(42);
        let pending = Arc::downgrade(&packet);
        callbacks.record(|| {
            callbacks.discard();
            Ok(packet)
        });
        assert!(pending.upgrade().is_none());
        assert!(callbacks.take().is_err());
        callbacks.record(|| panic!("copied a sample during cancellation"));
    }
}
