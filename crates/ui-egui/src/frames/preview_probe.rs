//! A cancelled probe must release its job. Treating it as a miss would start a render.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(super) struct Cancelled;

pub(super) fn probe<T>(enabled: bool, cancel: &AtomicBool, read: impl FnOnce() -> Option<T>) -> Result<Option<T>, Cancelled> {
    if cancel.load(Ordering::Relaxed) {
        // Count only cancellations seen before a local read. A later cancellation
        // belongs to the post-miss render checkpoint, not this denominator.
        static SKIPPED: AtomicUsize = AtomicUsize::new(0);
        static DISABLED: AtomicUsize = AtomicUsize::new(0);
        let (decision, counter) = if enabled { ("skipped", &SKIPPED) } else { ("disabled", &DISABLED) };
        let total = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        log::debug!("cancelled preview disk probe decision={decision} process_total={total}");
        if enabled {
            return Err(Cancelled);
        }
    }
    Ok(read())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opted_in_cancelled_jobs_skip_the_read() {
        for enabled in [false, true] {
            for cancelled in [false, true] {
                for hit in [None, Some(7)] {
                    let mut reads = 0;
                    let result = probe(enabled, &AtomicBool::new(cancelled), || {
                        reads += 1;
                        hit
                    });
                    if enabled && cancelled {
                        assert_eq!(reads, 0);
                        assert!(result.is_err());
                    } else {
                        assert_eq!(reads, 1);
                        assert_eq!(result.ok(), Some(hit));
                    }
                }
            }
        }
    }

    #[test]
    fn cancellation_during_read_preserves_a_valid_hit() {
        let cancel = AtomicBool::new(false);
        let result = probe(true, &cancel, || {
            cancel.store(true, Ordering::Relaxed);
            Some(7)
        });
        assert_eq!(result.ok(), Some(Some(7)));
    }
}
