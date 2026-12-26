//! Native movie worker and encoder admission. Callers request the entire
//! concurrent demand, including the submitting worker, before starting work.
//! A refusal is final for that attempt. Never wait with a partial reservation.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static USED: AtomicU64 = AtomicU64::new(0);

/// Opt-in for movie callers. Explicit requests to [`try_acquire`] always
/// participate, so another native caller can use the same ledger directly.
pub fn enabled() -> bool {
    std::env::var("EFFECTCRAFT_PROCESS_RESOURCES").is_ok_and(|v| v == "1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resources {
    pub workers: usize,
    /// Estimated encoder working set, separate from render batch admission.
    pub bytes: usize,
    pub sessions: usize,
}

impl Resources {
    pub(crate) fn limits() -> Self {
        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        let bytes = effectcraft_render::memory::Accountant::global().budget().min(crate::CACHE_BUDGET);
        let sessions = std::env::var("EFFECTCRAFT_PROCESS_SESSIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        Self { workers: workers.min(u16::MAX as usize), bytes, sessions: sessions.min(u16::MAX as usize) }
    }

    // One compare-exchange admits all three dimensions. The process ceiling
    // fits 32 bits of bytes and 16 bits each of workers and sessions. Reject
    // unrepresentable requests before packing, including on 32-bit hosts.
    fn packed(self) -> Option<u64> {
        let bytes = u32::try_from(self.bytes).ok()?;
        let workers = u16::try_from(self.workers).ok()?;
        let sessions = u16::try_from(self.sessions).ok()?;
        Some(u64::from(bytes) | (u64::from(workers) << 32) | (u64::from(sessions) << 48))
    }

    fn unpack(bits: u64) -> Self {
        Self { bytes: bits as u32 as usize, workers: (bits >> 32) as u16 as usize, sessions: (bits >> 48) as usize }
    }

    fn reserve(self, used: &'static AtomicU64, limits: Self) -> Option<Grant> {
        let before = used.load(Relaxed);
        let live = Self::unpack(before);
        let after = Self {
            workers: live.workers.checked_add(self.workers)?,
            bytes: live.bytes.checked_add(self.bytes)?,
            sessions: live.sessions.checked_add(self.sessions)?,
        };
        if after.workers > limits.workers || after.bytes > limits.bytes || after.sessions > limits.sessions {
            return None;
        }
        let charge = self.packed()?;
        used.compare_exchange(before, after.packed()?, Relaxed, Relaxed).ok()?;
        Some(Grant { used, charge })
    }
}

/// Own until the last worker or helper has drained, including on cancellation.
/// The counters carry no payload or synchronization for the admitted work.
#[must_use]
#[derive(Debug)]
pub struct Grant {
    used: &'static AtomicU64,
    charge: u64,
}

impl Grant {
    pub fn reserved(&self) -> Resources {
        Resources::unpack(self.charge)
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        // Each field still contains our own contribution, so subtraction
        // cannot borrow from the next field. No admission lock on teardown.
        self.used.fetch_sub(self.charge, Relaxed);
    }
}

/// Request an exact vector, including any helper workers and session count.
/// A concurrent change or insufficient room returns `None` without a charge.
/// A smaller accountant budget affects subsequent requests only.
pub fn try_acquire(workers: usize, bytes: usize, sessions: usize) -> Option<Grant> {
    Resources { workers, bytes, sessions }.reserve(&USED, Resources::limits())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_refusals_leave_the_entire_remainder_available() {
        static POOL: AtomicU64 = AtomicU64::new(0);
        let limits = Resources { workers: 4, bytes: 100, sessions: 2 };
        let first = Resources { workers: 3, bytes: 10, sessions: 1 };
        let held = first.reserve(&POOL, limits).unwrap();
        let rest = Resources { workers: 1, bytes: 90, sessions: 1 };
        for request in [
            Resources { workers: 2, ..rest },
            Resources { bytes: 91, ..rest },
            Resources { sessions: 2, ..rest },
            Resources { bytes: usize::MAX, ..rest },
        ] {
            assert!(request.reserve(&POOL, limits).is_none());
        }
        let other = rest.reserve(&POOL, limits).unwrap();
        drop(held);
        assert_eq!(Resources::unpack(POOL.load(Relaxed)), other.reserved());
        assert!(first.reserve(&POOL, Resources { bytes: 50, ..limits }).is_none());
        drop(other);
        assert!(limits.reserve(&POOL, limits).is_some());
    }

    #[test]
    fn cancelled_owner_keeps_the_session_until_helper_teardown() {
        static POOL: AtomicU64 = AtomicU64::new(0);
        let all = Resources { workers: 2, bytes: 10, sessions: 1 };
        let session = Resources { workers: 0, bytes: 0, sessions: 1 };
        let grant = all.reserve(&POOL, all).unwrap();
        let helper = std::thread::spawn(move || {
            let _draining = grant;
            assert!(session.reserve(&POOL, all).is_none());
            Err::<(), _>(crate::ExportError::Cancelled)
        });
        assert!(matches!(helper.join(), Ok(Err(crate::ExportError::Cancelled))));
        assert!(all.reserve(&POOL, all).is_some());
    }
}
