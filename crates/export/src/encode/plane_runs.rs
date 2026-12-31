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

/// Pull packed pictures only when the planner grants a conversion slot.
/// A packet batch belongs to its submission even when the codec delays
/// output. Keep the actual frame ID through the write and audio receipt.
#[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
pub(super) fn drain<P, T, U>(
    plan: &mut crate::credits::pipeline::Planner<P>,
    mut input: impl Iterator<Item = (RangeInclusive<u64>, T)>,
    end: u64,
    mut encode: impl FnMut(u64, &T) -> crate::Result<U>,
    mut write: impl FnMut(u64, U, Option<u64>) -> crate::Result<Option<u64>>,
) -> crate::Result<u64> {
    use crate::credits::{Stage, pipeline::Work};
    let invalid = || super::enc("invalid packed frame handoff");
    let mut held = None;
    let mut picture = None;
    let mut packets = None;
    while let Some(work) = plan.dispatch().map_err(|_| invalid())? {
        let mut result = work;
        match work.stage {
            Stage::Convert => {
                if held.is_none() {
                    let Some((run, pixels)) = input.next() else {
                        // Let the caller report a producer error before a short batch.
                        return Ok(work.frame);
                    };
                    if !in_sequence(&run, work.frame, end) {
                        return Err(invalid());
                    }
                    held = Some((run, pixels));
                }
                let (run, _) = held.as_mut().ok_or_else(invalid)?;
                result.frame = run.next().ok_or_else(invalid)?;
                picture = Some(result.frame);
            }
            Stage::Encode => {
                let frame = picture.take().ok_or_else(invalid)?;
                let (run, pixels) = held.as_ref().ok_or_else(invalid)?;
                packets = Some((frame, encode(frame, pixels)?));
                if run.is_empty() {
                    held = None;
                }
                result.frame = frame;
            }
            Stage::Mux => {
                let (frame, batch) = packets.take().ok_or_else(invalid)?;
                let audio_until = write(frame, batch, work.audio_until)?;
                result = Work { frame, audio_until, ..work };
            }
            _ => return Err(invalid()),
        }
        plan.complete(result).map_err(|_| invalid())?;
    }
    if !plan.finished() || input.next().is_some() {
        return Err(invalid());
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc::sync_channel};

    #[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
    #[test]
    fn packed_consumer_keeps_absolute_ids_and_only_mixes_at_the_original_boundary() {
        use crate::credits::pipeline::Planner;
        let mut written = Vec::new();
        for (frames, run) in [(5..7, 5..=6), (7..8, 7..=7)] {
            let mut plan = Planner::packed((), frames.clone(), Some(8));
            drain(
                &mut plan,
                [(run, 12)].into_iter(),
                frames.end,
                |k, p| Ok((k, *p)),
                |k, packet, mix| {
                    assert_eq!(packet, (k, 12));
                    written.push((k, mix));
                    Ok(mix)
                },
            )
            .unwrap();
            assert!(plan.finished());
        }
        assert_eq!(written, [(5, None), (6, None), (7, Some(8))]);
    }

    #[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
    #[test]
    fn packed_consumer_rejects_a_bad_run_before_encoding_and_disconnects_the_producer() {
        let mut plan = crate::credits::pipeline::Planner::packed((), 5..8, None);
        let (tx, rx) = sync_channel(0);
        std::thread::scope(|scope| {
            let producer = scope.spawn(move || {
                tx.send((6..=7, ())).unwrap();
                assert!(tx.send((7..=7, ())).is_err());
            });
            let result = drain(&mut plan, rx.into_iter(), 8, |_, _| -> crate::Result<()> { panic!("encoded a shifted frame") }, |_, _, _| Ok(None));
            assert!(result.is_err());
            producer.join().unwrap();
        });
        assert!(!plan.finished());
    }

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
