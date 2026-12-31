//! The ready queues retain encoded packets, separately from render-window admission.
//! Only the reservations survive a render or callback, never the accounting lock.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use effectcraft_render::memory::{Accountant, Candidate, MemoryHolder};

const WATERMARK: u128 = 64 << 20;
static SHARED: Budget = Budget::new();

/// The shared queues as the memory accountant sees them: packets waiting for the muxer and the
/// room claimed for the pass that is encoding. Nothing here can be dropped, so other caches give
/// way for it.
struct Holder(&'static Budget);

impl MemoryHolder for Holder {
    fn name(&self) -> &'static str {
        "Export packet queues"
    }

    fn bytes(&self) -> usize {
        let used = self.0.usage();
        // Packets the claiming pass has queued are already inside its claim:
        // counting both would charge them twice until the claim is released.
        let claim = used.reserved.saturating_sub(used.reserved_added.min(used.reserved));
        usize::try_from(used.queued.saturating_add(claim)).unwrap_or(usize::MAX)
    }

    fn oldest(&self) -> Option<Candidate> {
        None
    }

    fn drop_oldest(&self) -> usize {
        0
    }
}

/// [`SHARED`], known to the accountant when the memory governor is on.
fn shared() -> &'static Budget {
    static HOLDER: OnceLock<Arc<dyn MemoryHolder>> = OnceLock::new();
    if effectcraft_render::memory::governor_enabled() {
        // Registered once: the holder lives in `HOLDER` for the process.
        HOLDER.get_or_init(|| {
            let holder: Arc<dyn MemoryHolder> = Arc::new(Holder(&SHARED));
            Accountant::global().register(&holder);
            holder
        });
    }
    &SHARED
}

struct Usage {
    queued: u128,
    /// Headroom at the start of the one pass whose packet sizes are still unknown.
    /// Remains claimed even if another queue drains during the pass.
    reserved: u128,
    /// Bytes that pass has queued so far, already counted in `queued`.
    reserved_added: u128,
    /// Which pass holds the claim, so only its queue transfers charge into it.
    generation: u64,
}

pub(super) struct Budget(Mutex<Usage>);

impl Budget {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(Usage { queued: 0, reserved: 0, reserved_added: 0, generation: 0 }))
    }

    pub(super) fn queue(&'static self) -> Queued {
        Queued { shared: Some(self), bytes: 0, claim: 0 }
    }

    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        let used = self.usage();
        used.queued == 0 && used.reserved == 0
    }

    fn usage(&self) -> std::sync::MutexGuard<'_, Usage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The charge of the packets still in a single scheduler's ready queues.
#[derive(Default)]
pub(super) struct Queued {
    shared: Option<&'static Budget>,
    bytes: u128,
    /// The claim generation this queue last reserved (0: none).
    claim: u64,
}

impl Queued {
    pub(super) fn new(parallel: bool) -> Self {
        if parallel && std::env::var("EFFECTCRAFT_SHARED_GOP_BUDGET").is_ok_and(|value| value == "1") { shared().queue() } else { Self::default() }
    }

    pub(super) fn full(&self) -> bool {
        self.bytes >= WATERMARK
    }

    /// Read only while holding Growth. Other queues can drain, but cannot grow
    /// until this pass has transferred its packet charges.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn remaining(&self, _growth: &Growth) -> usize {
        let queued = self.shared.map_or(self.bytes, |shared| shared.usage().queued);
        WATERMARK.saturating_sub(queued) as usize
    }

    /// Claim the remaining space before scheduling optional pictures. Packet sizes are not
    /// known until after encode, when it is too late to discard an advanced encoder's output.
    /// Even under contention the caller always produces the next picture due.
    pub(super) fn reserve(&mut self) -> Option<Growth> {
        if self.full() {
            return None;
        }
        if let Some(shared) = self.shared {
            let mut used = shared.usage();
            if used.reserved != 0 || used.queued >= WATERMARK {
                return None;
            }
            used.reserved = WATERMARK - used.queued;
            used.reserved_added = 0;
            used.generation = used.generation.wrapping_add(1).max(1);
            self.claim = used.generation;
        }
        Some(Growth(self.shared))
    }

    pub(super) fn add(&mut self, bytes: usize) {
        self.bytes += bytes as u128;
        if let Some(shared) = self.shared {
            let mut used = shared.usage();
            used.queued += bytes as u128;
            if used.reserved != 0 && self.claim == used.generation {
                used.reserved_added += bytes as u128;
            }
        }
    }

    pub(super) fn consume(&mut self, bytes: usize) {
        self.release(bytes as u128);
    }

    pub(super) fn clear(&mut self) {
        self.release(self.bytes);
    }

    fn release(&mut self, bytes: u128) {
        self.bytes -= bytes;
        if bytes != 0
            && let Some(shared) = self.shared
        {
            shared.usage().queued -= bytes;
        }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Release the claim after actual packet capacities have been charged, or if work is aborted.
pub(super) struct Growth(Option<&'static Budget>);

impl Drop for Growth {
    fn drop(&mut self) {
        if let Some(shared) = self.0 {
            let mut used = shared.usage();
            used.reserved = 0;
            used.reserved_added = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draining_during_a_pass_cannot_admit_a_second_overshoot() {
        static POOL: Budget = Budget::new();
        let mut first = POOL.queue();
        let mut second = POOL.queue();
        let growth = first.reserve().unwrap();
        first.add(2 << 20);
        drop(growth);

        let growth = second.reserve().unwrap();
        first.consume(2 << 20);
        assert!(first.reserve().is_none());
        second.add(128 << 20);
        drop(growth);
        assert!(first.reserve().is_none());
        drop(second);
        assert!(first.reserve().is_some());
        assert!(POOL.idle());
    }

    #[test]
    fn a_pass_stays_charged_from_its_claim_until_its_packets_are_muxed() {
        static POOL: Budget = Budget::new();
        let holder = Holder(&POOL);
        let mut queue = POOL.queue();
        let growth = queue.reserve().unwrap();
        assert_eq!(holder.bytes(), WATERMARK as usize, "charged before a packet exists");
        queue.add(2 << 20);
        assert_eq!(holder.bytes(), WATERMARK as usize, "queued packets are inside the claim, not on top of it");
        drop(growth);
        assert_eq!(holder.bytes(), 2 << 20);
        queue.clear();
        assert_eq!(holder.bytes(), 0);
    }
}
