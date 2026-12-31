//! Idle instances per plug-in. A successful request hints at reusable guest
//! capacity, but only a fresh ec_alloc call can establish the current buffer.

use super::MAX_MEMORY;

const MAX_IDLE: usize = 4;

/// Prefer the smallest fitting power-of-two class. Within a class prefer a
/// previous request that covered the full buffer. If all need growth, grow
/// the largest one. Ties favour the most recently returned instance.
pub(super) fn select(requests: impl DoubleEndedIterator<Item = usize> + ExactSizeIterator, bytes: usize) -> Option<usize> {
    requests
        .enumerate()
        .rev()
        .min_by_key(
            |&(_, previous)| {
                if previous >= bytes { (false, previous.checked_next_power_of_two().unwrap_or(usize::MAX)) } else { (true, usize::MAX - previous) }
            },
        )
        .map(|(index, _)| index)
}

/// Charge actual linear memory, including guest scratch space, against one
/// instance's memory limit across the whole idle pool.
pub(super) fn fits(mut idle: impl ExactSizeIterator<Item = usize>, incoming: usize) -> bool {
    idle.len() < MAX_IDLE && idle.try_fold(incoming, usize::checked_add).is_some_and(|total| total <= MAX_MEMORY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_warm_class_without_rounding_up_capacity() {
        assert_eq!(select([120, 256, 100].into_iter(), 110), Some(0));
        assert_eq!(select([120, 256, 112].into_iter(), 110), Some(2));
    }

    #[test]
    fn grows_largest_on_miss_or_instantiates_when_empty() {
        assert_eq!(select([128, 64].into_iter(), 129), Some(0));
        assert_eq!(select([].into_iter(), 129), None);
    }

    #[test]
    fn bounds_idle_count_and_guest_bytes_independently() {
        assert!(fits([MAX_MEMORY / 2].into_iter(), MAX_MEMORY / 2));
        assert!(!fits([MAX_MEMORY / 2].into_iter(), MAX_MEMORY / 2 + 1));
        assert!(!fits([0; MAX_IDLE].into_iter(), 0));
        assert!(!fits([1].into_iter(), usize::MAX));
    }
}
