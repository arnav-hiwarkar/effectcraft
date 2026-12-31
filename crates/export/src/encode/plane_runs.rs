//! Transport only. The compositor already proved that these indices share one
//! picture. Never infer a hold from pixel similarity or join separate runs.
use std::ops::RangeInclusive;

pub(super) fn send(indices: &[u64], coalesce: bool, mut enqueue: impl FnMut(RangeInclusive<u64>) -> bool) -> bool {
    let Some((&first, &last)) = indices.first().zip(indices.last()) else { return true };
    // Sparse, duplicate or reordered requests must reach the consumer exactly
    // as supplied so its sequence check can reject them.
    if coalesce && indices.windows(2).all(|pair| pair[0].checked_add(1) == Some(pair[1])) {
        enqueue(first..=last)
    } else {
        indices.iter().all(|&k| enqueue(k..=k))
    }
}

/// Validate the entire message before submitting even its first frame.
pub(super) fn in_sequence(run: &RangeInclusive<u64>, next: u64, end: u64) -> bool {
    !run.is_empty() && *run.start() == next && *run.end() < end
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc::sync_channel};

    #[test]
    fn held_handoff_preserves_every_submission_and_picture() {
        let pictures = [Arc::new(10), Arc::new(20)];
        for coalesce in [false, true] {
            let (tx, rx) = sync_channel(1);
            std::thread::scope(|scope| {
                let source = &pictures;
                scope.spawn(move || {
                    for (indices, picture) in [(&[5, 6, 7][..], &source[0]), (&[8, 9][..], &source[1])] {
                        assert!(send(indices, coalesce, |run| tx.send((run, Arc::clone(picture))).is_ok()));
                    }
                });
                let mut submissions = Vec::new();
                let mut messages = 0;
                for (run, picture) in rx {
                    assert!(in_sequence(&run, 5 + submissions.len() as u64, 10));
                    messages += 1;
                    for k in run {
                        assert!(Arc::ptr_eq(&picture, &pictures[usize::from(k >= 8)]));
                        submissions.push(k);
                    }
                }
                assert_eq!(submissions, (5..10).collect::<Vec<_>>());
                assert_eq!(messages, if coalesce { pictures.len() } else { submissions.len() });
            });
        }
    }

    #[test]
    fn reject_overlapping_missing_empty_and_overlong_runs() {
        for (start, last) in [(4, 6), (6, 7), (5, 4), (5, 10), (5, u64::MAX)] {
            assert!(!in_sequence(&(start..=last), 5, 10));
        }
    }

    #[test]
    fn malformed_indices_are_never_repaired_and_disconnect_stops_delivery() {
        for indices in [[1, 3, 3], [2, 1, 4], [u64::MAX, 0, 1]] {
            let mut seen = Vec::new();
            assert!(send(&indices, true, |run| {
                seen.extend(run);
                true
            }));
            assert_eq!(seen, indices);
        }
        let (tx, rx) = sync_channel(1);
        drop(rx);
        assert!(!send(&[1, 2], true, |run| tx.send(run).is_ok()));
    }
}
