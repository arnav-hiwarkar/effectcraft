//! Process-wide GPU readback diagnostics. Compare snapshots around an isolated workload
//! after draining pending maps. A zero delta alone cannot establish GPU residency.

use std::sync::Mutex;

/// Successful CPU view acquisitions, including views whose subsequent unpack fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Number of acquired views across all contexts.
    pub views: u64,
    /// Full mapped ranges including padding and spare capacity. Actual bus traffic can differ.
    pub mapped_bytes: u64,
}

static TOTALS: Mutex<Totals> = Mutex::new(Totals { views: 0, mapped_bytes: 0 });

/// Return a consistent cumulative snapshot without resetting other observers' counts.
pub fn snapshot() -> Totals {
    *TOTALS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn record(bytes: usize) {
    let mut totals = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
    totals.views = totals.views.saturating_add(1);
    totals.mapped_bytes = totals.mapped_bytes.saturating_add(bytes as u64);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn concurrent_maps_are_visible_together() {
        let before = snapshot();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| record(512));
            }
        });
        // Other tests may also be reading GPU buffers.
        let after = snapshot();
        assert!(after.views >= before.views + 4);
        assert!(after.mapped_bytes >= before.mapped_bytes + 2048);
    }
}
