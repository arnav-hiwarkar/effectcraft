//! Alternate two already admitted render windows. Rendering and conversion
//! own the next pair. Encoding and muxing own the current pair. Joining at
//! the exchange is the backpressure mechanism, including on either error.
//! Neither task waits for a message or another grant from its peer.
use std::ops::Range;
use std::time::Duration;

use super::{Beside, Cx, Result, check_movie_stop, enc};

// Time contiguous samples of the existing two-picture stream and the
// alternative on the same job. A sample includes progress and the first
// fill. Never replay work for the experiment.
pub(super) const SAMPLE: u64 = 24;

#[derive(Default)]
pub(super) struct Probe {
    start: Option<Duration>,
    next: u64,
}

// Include all prior work and allow one ordinary window for the tail.
// The adjacent samples may differ in complexity. This is a projection,
// never a speed measurement against a second export.
fn worthwhile(prefix: Duration, baseline: Duration, pilot: Duration, frames: u64) -> bool {
    if baseline.is_zero() || pilot.is_zero() || frames < SAMPLE * 2 {
        return false;
    }
    let windows = frames.div_ceil(2) as f64;
    let ordinary = baseline.as_secs_f64() / (SAMPLE / 2) as f64;
    let paired = pilot.as_secs_f64() / (SAMPLE / 2) as f64;
    let common = prefix.as_secs_f64() + ordinary;
    let gain = (common + windows * ordinary) / (common + windows * paired);
    log::debug!(target: "effectcraft_export", "packed FIFO: baseline {baseline:?}, pilot {pilot:?}, projected whole export {gain:.3}x");
    gain >= 1.2
}

impl Probe {
    /// Called only on the existing packed path. Any gap, including Auto
    /// changing backend or a replay seam, abandons the comparison.
    pub(super) fn pilot(&mut self, i: u64, total: u64, elapsed: Duration) -> bool {
        if i == 2 && total >= 2 + 3 * SAMPLE {
            self.start = Some(elapsed);
            self.next = i;
        }
        if self.start.is_none() || self.next != i {
            self.start = None;
            return false;
        }
        self.next += 2;
        i == 2 + SAMPLE
    }

    pub(super) fn keep(&mut self, prefix: Duration, elapsed: Duration, frames: u64) -> bool {
        let Some(start) = self.start.take() else { return false };
        worthwhile(prefix, prefix.saturating_sub(start), elapsed.saturating_sub(prefix), frames)
    }
}

type Pair<T> = [Option<T>; 2];

fn fill<T>(
    span: Range<u64>,
    produce: &mut impl FnMut(Range<u64>, &mut dyn FnMut(u64, T) -> bool) -> Result<bool>,
) -> Result<Option<Pair<T>>> {
    if span.is_empty() {
        return Ok(None);
    }
    let mut pair = [None, None];
    let mut expected = span.clone();
    let mut slots = pair.iter_mut();
    let mut invalid = false;
    let active = produce(span.clone(), &mut |k, picture| {
        if !invalid && expected.next() == Some(k)
            && let Some(slot) = slots.next()
        {
            *slot = Some(picture);
            return true;
        }
        invalid = true;
        false
    })?;
    if !invalid && !active && expected == span {
        // The backend declined before dispatch. Return to ordinary selection.
        return Ok(None);
    }
    if invalid || !active || !expected.is_empty() {
        return Err(enc("incomplete or out-of-order packed FIFO window"));
    }
    Ok(Some(pair))
}

/// Return the first unconsumed index. Only the caller touches progress,
/// after both sides have retired, so a callback may itself start an export.
pub(super) async fn run<T: Send>(
    job: &Cx<'_>,
    beside: &Beside,
    span: Range<u64>,
    mut produce: impl FnMut(Range<u64>, &mut dyn FnMut(u64, T) -> bool) -> Result<bool>,
    mut submit: impl FnMut(u64, T) -> Result<()> + Send,
    mut advance: impl FnMut(u64) -> Result<()>,
) -> Result<u64> {
    let window = |start: u64| start..start.saturating_add(2).min(span.end);
    let mut start = span.start;
    check_movie_stop(job)?;
    let mut ready = fill(window(start), &mut produce)?;
    while let Some(current) = ready {
        check_movie_stop(job)?;
        let range = window(start);
        let end = range.end;
        let next = async { fill(window(end), &mut produce) };
        let (written, rendered) = job
            .beside(beside, next, || -> Result<()> {
                for (k, picture) in range.zip(current) {
                    check_movie_stop(job)?;
                    submit(k, picture.ok_or_else(|| enc("missing packed FIFO picture"))?)?;
                }
                Ok(())
            })
            .await?;
        // A concurrent stop must not mask a producer failure. A codec
        // or mux error still takes precedence over speculative work.
        if matches!(&written, Err(crate::ExportError::Cancelled)) {
            rendered?;
            return Err(crate::ExportError::Cancelled);
        }
        written?;
        ready = rendered?;
        check_movie_stop(job)?;
        advance(end - start)?;
        start = end;
    }
    Ok(start)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    use effectcraft_color::Label;
    use effectcraft_project::{Comp, ItemKind, Project};
    use effectcraft_render::{NoFootage, passes::block_on};
    use effectcraft_time::{FrameRate, Tick};

    use super::*;
    use crate::{ExportError, Job, JobOptions, OutputFormat, OutputModule, RenderSettings};

    fn exercise(test: impl FnOnce(&Cx<'_>, &AtomicBool)) {
        let mut project = Project::default();
        let comp = Comp::new(32, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("FIFO", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let stop = AtomicBool::new(false);
        let job = Job {
            project: &project,
            footage: &NoFootage,
            comp: id,
            accel: None,
            expr: None,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::H264),
            path: "fifo.mp4",
            nested_switches: true,
            sink: None,
            options: JobOptions { stop: Some(&stop), ..Default::default() },
        };
        let cx = Cx::new(&job);
        test(&cx, &stop);
    }

    #[derive(Default)]
    struct Counts {
        live: AtomicUsize,
        peak: AtomicUsize,
    }

    struct Frame<'a>(u64, &'a Counts);

    impl Counts {
        fn frame(&self, i: u64) -> Frame<'_> {
            let live = self.live.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(live, SeqCst);
            Frame(i, self)
        }
    }

    impl Drop for Frame<'_> {
        fn drop(&mut self) {
            self.1.live.fetch_sub(1, SeqCst);
        }
    }

    #[test]
    fn slow_producer_or_consumer_preserves_order_and_backpressure_through_odd_tail() {
        exercise(|cx, _| {
            for slow_producer in [true, false] {
                let counts = Counts::default();
                let mut outputs = Vec::new();
                let mut progress = 0;
                let end = block_on(run(
                    cx,
                    Beside::shared(),
                    6..25,
                    |span, send| {
                        if slow_producer {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        for i in span {
                            assert!(send(i, counts.frame(i)));
                        }
                        Ok(true)
                    },
                    |k, frame| {
                        if !slow_producer {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        assert_eq!(k, frame.0);
                        outputs.push(k);
                        Ok(())
                    },
                    |n| {
                        progress += n;
                        Ok(())
                    },
                ))
                .unwrap();
                assert_eq!(outputs, (6..25).collect::<Vec<_>>());
                assert_eq!(progress, end - 6);
                assert!(counts.peak.load(SeqCst) <= 4);
                assert_eq!(counts.live.load(SeqCst), 0);
            }
        });
    }

    #[test]
    fn the_next_window_can_start_while_the_first_consumer_is_stalled() {
        use std::sync::mpsc::sync_channel;

        exercise(|cx, _| {
            let beside = Beside::shared();
            let parallel = beside.render_pool().is_some();
            let (started, rendering) = sync_channel(1);
            let (accepted, consuming) = sync_channel(1);
            // No throughput assertion. Bound both test-only waits so a
            // reintroduced drain fails instead of hanging the test runner.
            let timeout = Duration::from_secs(10);
            let end = block_on(run(
                cx,
                beside,
                0..4,
                move |span, send| {
                    if span.start == 2 && parallel {
                        started.send(()).unwrap();
                        consuming.recv_timeout(timeout).unwrap();
                    }
                    for i in span {
                        assert!(send(i, i));
                    }
                    Ok(true)
                },
                move |k, picture| {
                    if k == 0 && parallel {
                        rendering.recv_timeout(timeout).unwrap();
                        accepted.send(()).unwrap();
                    }
                    assert_eq!(k, picture);
                    Ok(())
                },
                |_| Ok(()),
            ))
            .unwrap();
            assert_eq!(end, 4);
        });
    }

    #[test]
    fn failure_or_cancellation_releases_both_windows_before_return() {
        exercise(|cx, stop| {
            for failure in ["producer", "consumer", "progress", "stop", "decline", "missing", "reorder", "both"] {
                stop.store(false, SeqCst);
                let counts = Counts::default();
                let mut outputs = Vec::new();
                let result = block_on(run(
                    cx,
                    Beside::shared(),
                    0..12,
                    |span, send| {
                        if span.start == 2 && failure == "decline" {
                            return Ok(false);
                        }
                        for i in span {
                            if i == 3 {
                                match failure {
                                    "producer" | "both" => return Err(crate::io("producer failed")),
                                    "stop" => stop.store(true, SeqCst),
                                    "missing" => break,
                                    "reorder" => {
                                        send(i - 1, counts.frame(i));
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                            send(i, counts.frame(i));
                        }
                        Ok(true)
                    },
                    |k, _frame| {
                        if failure == "both" {
                            return Err(ExportError::Cancelled);
                        }
                        if failure == "consumer" && k == 1 {
                            return Err(enc("consumer failed"));
                        }
                        outputs.push(k);
                        Ok(())
                    },
                    |_| if failure == "progress" { Err(ExportError::Cancelled) } else { Ok(()) },
                ));
                match failure {
                    "producer" | "both" => assert!(matches!(result, Err(ExportError::Io(_)))),
                    "progress" | "stop" => assert!(matches!(result, Err(ExportError::Cancelled))),
                    "decline" => assert_eq!(result.unwrap(), 2),
                    _ => assert!(matches!(result, Err(ExportError::Encode(_)))),
                }
                assert!(outputs.iter().all(|&k| k < 2));
                assert_eq!(counts.live.load(SeqCst), 0);
            }
        });
    }

    #[test]
    fn a_fast_pilot_must_recover_enough_of_the_whole_movie() {
        let ms = Duration::from_millis;
        let baseline = ms(2010);
        let pilot = ms(1595);
        assert!(worthwhile(ms(2719), baseline, pilot, 214));
        assert!(!worthwhile(ms(12000), baseline, pilot, 214));
        assert!(!worthwhile(ms(2719), baseline, ms(1900), 214));
        assert!(!worthwhile(ms(2719), baseline, Duration::ZERO, 214));
        let mut probe = Probe::default();
        for k in (2..2 + SAMPLE).step_by(2).filter(|&k| k != 10) {
            assert!(!probe.pilot(k, 240, ms(k)));
        }
        assert!(!probe.pilot(2 + SAMPLE, 240, ms(2010)));
    }
}
