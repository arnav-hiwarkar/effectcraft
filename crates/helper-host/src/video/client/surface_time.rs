//! Time on the single exchange sender. Slot waits and control messages can
//! overlap the encoder and must not be charged as surface writes.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct SurfaceTime {
    first: Option<Instant>,
    inputs: u64,
    surfaces: u64,
    written: u128,
    work: Duration,
}

impl SurfaceTime {
    /// Observe every dispatched picture so a switch from planes to surfaces
    /// mid-stream does not shorten the denominator. A proven surface repeat
    /// spends time on proof but writes zero bytes.
    pub(super) fn record(&mut self, start: Instant, surface: bool, bytes: u64, elapsed: Duration) {
        self.first.get_or_insert(start);
        self.inputs += 1;
        if surface {
            self.surfaces += 1;
            self.written += u128::from(bytes);
            self.work = self.work.saturating_add(elapsed);
        }
    }

    pub(super) fn summary(&self, layout: &str, flush: Instant) -> Option<String> {
        if self.surfaces == 0 {
            return None;
        }
        let wall = flush.checked_duration_since(self.first?)?.as_nanos();
        let work = self.work.as_nanos();
        if wall == 0 || work > wall {
            return None;
        }
        // A screening bound for this sender stage alone. Proof, scheduling
        // and file I/O are included. Never extrapolate to native import.
        let screen = if work * 100 < wall * 8 { "below 8%" } else { "at least 8%" };
        let percent = 100.0 * work as f64 / wall as f64;
        Some(format!(
            "host {layout} surface preparation {}/{} inputs, {} B written, {work} ns of {wall} ns first input to flush ({percent:.3}%, {screen}, sender only)",
            self.surfaces, self.inputs, self.written
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_stream_counts_surface_proof_but_excludes_planar_work_and_explicit_repeats() {
        let mut timer = SurfaceTime::default();
        let first = Instant::now();
        let at = |n| first + Duration::from_millis(n);
        timer.record(first, false, 4096, Duration::from_millis(30));
        assert!(timer.summary("nv12", at(100)).is_none());
        timer.record(at(40), true, 512, Duration::from_millis(7));
        timer.record(at(55), false, 0, Duration::ZERO);
        timer.record(at(75), true, 0, Duration::from_millis(1));
        let line = timer.summary("nv12", at(100)).unwrap();
        assert!(line.contains("2/4 inputs, 512 B written"));
        assert!(line.contains("at least 8%"));
        assert!(timer.summary("nv12", at(101)).unwrap().contains("below 8%"));
        assert!(timer.summary("nv12", first).is_none());
    }
}
