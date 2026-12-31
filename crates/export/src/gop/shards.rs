//! Ordered commit of independently scheduled closed groups. Keep the
//! next mux picture outside the speculative storage budget.
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use rayon::prelude::*;
use web_time::Instant;

use super::dispatch::{Dispatch, alongside, incomplete};
use super::{Batch, budget};
use crate::credits::{self, Permit, Stage::Mux};
use crate::pipeline::{Stage, catch_encode};
use crate::{Cx, ExportError, Result};

struct Receipt<P> {
    index: u64,
    packet: P,
    permit: Permit,
}

struct Plan {
    run: Range<u64>,
    slot: usize,
    acquire: fn(usize) -> Option<Permit>,
}

struct Task {
    worker: usize,
    index: u64,
    permit: Permit,
}

struct Pass {
    tasks: Vec<Task>,
    // Keep the growth claim through render, encode and transfer to Queued.
    _growth: budget::Growth,
}

impl Plan {
    fn pass<P>(&self, head: usize, cap: usize, dispatch: &mut Dispatch, batch: &mut Batch<'_, Receipt<P>>) -> Result<Option<Pass>> {
        if cap <= 1 {
            return Ok(None);
        }
        let Some(growth) = batch.buffered.reserve() else { return Ok(None) };
        let slots = (cap - 1).min(batch.buffered.remaining(&growth) / self.slot);
        if slots == 0 {
            return Ok(None);
        }
        let mut tasks = Vec::new();
        for worker in dispatch.candidates(head) {
            if tasks.len() == slots {
                break;
            }
            if batch.ready[worker].len() >= 256 {
                continue;
            }
            let Some(permit) = (self.acquire)(self.slot) else { break };
            let Some(index) = dispatch.claim(worker)? else { break };
            tasks.push(Task { worker, index, permit });
        }
        Ok((!tasks.is_empty()).then_some(Pass { tasks, _growth: growth }))
    }
}

impl Pass {
    fn encode<E: Send, F: Send, P: Send>(
        self,
        encoders: &mut [Option<&mut E>],
        frames: impl ExactSizeIterator<Item = F>,
        job: &Cx<'_>,
        encode: &(impl Fn(&mut E, &F, u64) -> Result<(P, usize)> + Sync),
        dispatch: &mut Dispatch,
        batch: &mut Batch<'_, Receipt<P>>,
    ) -> Result<bool> {
        cancelled(job)?;
        if frames.len() != self.tasks.len() {
            return Err(incomplete());
        }
        // Take each mutable borrow at most once. The head encoder is
        // unavailable until its scoped task has joined.
        let mut available: Vec<_> = encoders.iter_mut().map(Option::as_deref_mut).collect();
        let mut work = Vec::with_capacity(self.tasks.len());
        for (task, frame) in self.tasks.into_iter().zip(frames) {
            let encoder = available[task.worker].take().ok_or_else(incomplete)?;
            work.push((encoder, frame, task));
        }
        let packets = catch_encode(|| {
            work.into_par_iter()
                .map(|(encoder, frame, task)| {
                    cancelled(job)?;
                    let (packet, size) = encode(encoder, &frame, task.index)?;
                    Ok((task, packet, size.saturating_add(size_of::<Receipt<P>>())))
                })
                .collect::<Result<Vec<_>>>()
        })??;
        cancelled(job)?;
        if packets.iter().any(|(task, _, bytes)| *bytes > task.permit.bytes(Mux)) {
            return Ok(false);
        }
        for (Task { worker, index, mut permit }, packet, bytes) in packets {
            dispatch.advance(worker, index)?;
            permit.shrink_to(Mux, bytes);
            batch.ready[worker].push_back(Receipt { index, packet, permit });
            batch.buffered.add(bytes);
        }
        Ok(true)
    }
}

pub(super) struct Shards<P> {
    plan: Plan,
    dispatch: Dispatch,
    next: Option<u64>,
    ready: Vec<VecDeque<Receipt<P>>>,
    buffered: budget::Queued,
    /// On oversize, only the current encoder is still at the mux position.
    head_only: Option<usize>,
    /// Sorted frame indices already counted before abandoning lookahead.
    credited: Vec<u64>,
}

fn cancelled(job: &Cx<'_>) -> Result<()> {
    if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) { Err(ExportError::Cancelled) } else { Ok(()) }
}

impl<P: Send> Shards<P> {
    pub(super) fn new(run: Range<u64>, interval: u64, count: usize, w: u32, h: u32, cuts: Option<crate::cuts::Cuts>) -> Self {
        // Admission estimate only. The encoder owns its transient output. A
        // packet may enter the reorder queue only if its capacity really fits.
        let slot = (w as usize).saturating_mul(h as usize).saturating_mul(4).saturating_add(64 << 10);
        Self {
            next: Some(run.start),
            dispatch: Dispatch::new(run.start, run.end, interval, count, cuts),
            plan: Plan { run, slot, acquire: |bytes| credits::try_acquire(Mux, bytes) },
            ready: (0..count).map(|_| VecDeque::new()).collect(),
            buffered: budget::Queued::new(true),
            head_only: None,
            credited: Vec::new(),
        }
    }

    pub(super) async fn batch<E: Send, F: Send, R: Future<Output = Vec<F>>>(
        &mut self,
        encoders: &mut [E],
        job: &Cx<'_>,
        range: Range<u64>,
        render: impl Fn(Vec<u64>) -> R,
        encode: impl Fn(&mut E, &F, u64) -> Result<(P, usize)> + Sync,
        mut progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<Vec<P>> {
        let mut batch = Batch { ready: &mut self.ready, buffered: &mut self.buffered, complete: false };
        let plan = &self.plan;
        let end = range.end;
        // A failed or dropped future cannot be resumed on advanced encoders.
        if self.next.take() != Some(range.start) || range.start > end || end > plan.run.end || encoders.len() != batch.ready.len() {
            return Err(incomplete());
        }
        cancelled(job)?;
        let mut out = Vec::new();
        out.try_reserve_exact(usize::try_from(end - range.start).map_err(|_| incomplete())?)
            .map_err(|_| ExportError::Encode("cannot reserve closed GOP mux batch".into()))?;

        if job.choice().is_none() && range.start == plan.run.start {
            // Auto's measurement needs the original contiguous sample.
            let frames = render(range.clone().collect()).await;
            cancelled(job)?;
            if frames.len() as u64 != end - range.start {
                return Err(incomplete());
            }
            job.timed(Stage::Encode, || {
                catch_encode(|| -> Result<()> {
                    for (k, frame) in range.zip(frames) {
                        cancelled(job)?;
                        let head = self.dispatch.head(k)?;
                        out.push(encode(&mut encoders[head], &frame, k)?.0);
                        self.dispatch.advance(head, k)?;
                    }
                    Ok(())
                })
            })??;
            progress(out.len() as u64)?;
        } else {
            let dispatch = &mut self.dispatch;
            for k in range {
                cancelled(job)?;
                if let Some(queue) = batch.ready.iter_mut().find(|q| q.front().is_some_and(|r| r.index == k)) {
                    let receipt = queue.pop_front().ok_or_else(incomplete)?;
                    out.push(receipt.packet);
                    batch.buffered.consume(receipt.permit.bytes(Mux));
                    continue;
                }
                let count = encoders.len();
                let cap = || job.cpu_cap().unwrap_or(count).min(count);
                let (head, pass) = match self.head_only {
                    Some(worker) => (worker, None),
                    None => {
                        let worker = dispatch.head(k)?;
                        (worker, plan.pass(worker, cap(), dispatch, &mut batch)?)
                    }
                };
                let mut indices = vec![k];
                if let Some(pass) = &pass {
                    indices.extend(pass.tasks.iter().map(|task| task.index));
                }
                let expected = indices.len();
                let mut frames = render(indices).await.into_iter();
                cancelled(job)?;
                if frames.len() != expected {
                    return Err(incomplete());
                }
                let frame = frames.next().ok_or_else(incomplete)?;
                let mut encoded = u64::from(self.credited.binary_search(&k).is_err());
                let (packet, fits) = if let Some(first) = pass {
                    let mut workers: Vec<_> = encoders.iter_mut().map(Some).collect();
                    let encoder = workers[head].take().ok_or_else(incomplete)?;
                    let finished = &OnceLock::<Instant>::new();
                    let encode = &encode;
                    let started = Instant::now();
                    let run = move || {
                        let packet = catch_encode(|| {
                            cancelled(job)?;
                            encode(encoder, &frame, k).map(|p| p.0)
                        });
                        job.add_time(Stage::Encode, started);
                        finished.get_or_init(Instant::now);
                        packet.and_then(std::convert::identity)
                    };
                    let ahead = async {
                        let mut pass = first;
                        let mut pictures = frames;
                        // Bound the work between progress callbacks. Refill
                        // only while the head is busy and the batch continues.
                        let mut rounds = (end - k).min(4);
                        loop {
                            let n = pass.tasks.len() as u64;
                            let started = Instant::now();
                            let fits = pass.encode(&mut workers, pictures, job, encode, dispatch, &mut batch);
                            // The head accounts for the overlapping part of this encode.
                            if let Some(&stopped) = finished.get() {
                                job.add_time(Stage::Encode, started.max(stopped));
                            }
                            if !fits? {
                                return Ok(false);
                            }
                            encoded += n;
                            rounds -= 1;
                            if rounds == 0 || finished.get().is_some() {
                                return Ok(true);
                            }
                            cancelled(job)?;
                            let Some(next) = plan.pass(head, cap(), dispatch, &mut batch)? else { return Ok(true) };
                            pictures = render(next.tasks.iter().map(|task| task.index).collect()).await.into_iter();
                            pass = next;
                        }
                    };
                    alongside(run, ahead).await?
                } else {
                    (job.timed(Stage::Encode, || catch_encode(|| encode(&mut encoders[head], &frame, k)))??.0, true)
                };
                cancelled(job)?;
                out.push(packet);
                if self.head_only.is_none() {
                    dispatch.advance(head, k)?;
                }
                if !fits {
                    // Discard every advanced speculative encoder. One queue
                    // may span disjoint groups, so credit only exact indices.
                    for queue in batch.ready.iter_mut() {
                        self.credited.extend(queue.drain(..).map(|receipt| receipt.index));
                    }
                    self.credited.sort_unstable();
                    batch.buffered.clear();
                    self.head_only = Some(head);
                    log::debug!(target: "effectcraft_export", "GOP packet exceeded lookahead reservation at frame {k}, continuing on the head encoder");
                }
                progress(encoded)?;
            }
        }
        if end == plan.run.end && batch.ready.iter().any(|queue| !queue.is_empty()) {
            return Err(incomplete());
        }
        progress(0)?;
        cancelled(job)?;
        self.next = Some(end);
        batch.complete = true;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::task::{Context, Waker};

    use effectcraft_render::passes::block_on;

    use super::super::tests::with_job;
    use super::*;
    use crate::credits::Pool;

    fn schedule(run: Range<u64>, acquire: fn(usize) -> Option<Permit>) -> Shards<u64> {
        let mut shards = Shards::new(run, 4, 3, 16, 16, None);
        shards.buffered = budget::Queued::default();
        shards.plan.acquire = acquire;
        shards
    }

    fn record(seen: &mut Vec<u64>, frame: &u64, k: u64) -> Result<(u64, usize)> {
        assert_eq!(*frame, k);
        seen.push(k);
        Ok((k, 1))
    }

    #[test]
    fn completed_workers_take_new_groups_behind_a_stalled_head_and_replay_only_exact_credits() {
        static POOL: Pool = Pool::new(1 << 20);
        with_job(|job| {
            for oversized in [false, true] {
                let mut shards = schedule(0..23, |bytes| POOL.acquire(&[(Mux, bytes)], usize::MAX));
                let mut lanes = vec![Vec::new(); 3];
                let mut done = 0_u64;
                // Hold frame zero back without relying on thread timing. Two
                // workers finish their groups and start another before drain.
                let head = shards.dispatch.head(0).unwrap();
                {
                    let mut workers: Vec<_> = lanes.iter_mut().map(Some).collect();
                    workers[head] = None;
                    let mut batch = Batch { ready: &mut shards.ready, buffered: &mut shards.buffered, complete: false };
                    for _ in 0..5 {
                        let pass = shards.plan.pass(head, 3, &mut shards.dispatch, &mut batch).unwrap().unwrap();
                        let frames: Vec<_> = pass.tasks.iter().map(|t| t.index).collect();
                        done += frames.len() as u64;
                        assert!(pass.encode(&mut workers, frames.into_iter(), &job, &record, &mut shards.dispatch, &mut batch).unwrap());
                    }
                    batch.complete = true;
                }
                assert!(lanes[head].is_empty());
                assert!(lanes.iter().any(|lane| lane.starts_with(&[4, 5, 6, 7, 12])));
                let encode = |seen: &mut Vec<u64>, frame: &u64, k: u64| {
                    if !k.is_multiple_of(4) {
                        assert_eq!(seen.last(), Some(&(k - 1)), "a partial GOP changed encoders");
                    }
                    let (k, size) = record(seen, frame, k)?;
                    Ok((k, if oversized && k == 13 { usize::MAX } else { size }))
                };
                let mut out = Vec::new();
                for range in [0..1, 1..9, 9..19, 19..23] {
                    let packets = block_on(shards.batch(&mut lanes, &job, range, ready, encode, |n| {
                        done += n;
                        Ok(())
                    }))
                    .unwrap();
                    out.extend(packets);
                }
                assert_eq!(out, (0..23).collect::<Vec<_>>());
                assert_eq!(done, out.len() as u64);
                if oversized {
                    assert_eq!(lanes[head], out);
                } else {
                    assert_eq!(lanes.iter().map(Vec::len).sum::<usize>(), out.len());
                }
                assert_eq!(POOL.receipt().live, 0);
            }
        });
    }

    #[test]
    fn suspended_pass_cannot_starve_a_second_export_or_retain_credits_after_drop() {
        static WATERMARK: budget::Budget = budget::Budget::new();
        static POOL: Pool = Pool::new(1 << 20);
        with_job(|job| {
            let make = || {
                let mut shards = schedule(0..16, |bytes| POOL.acquire(&[(Mux, bytes)], usize::MAX));
                shards.buffered = WATERMARK.queue();
                shards
            };
            let mut first = make();
            let mut second = make();
            let mut lanes = vec![Vec::new(); 3];
            let mut others = lanes.clone();
            block_on(first.batch(&mut lanes, &job, 0..1, ready, record, |_| Ok(()))).unwrap();
            let mut paused = Box::pin(first.batch(&mut lanes, &job, 1..2, |_| pending::<Vec<u64>>(), record, |_| Ok(())));
            assert!(paused.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            let reserved = POOL.receipt().live;
            assert!(reserved > 0);
            let out = block_on(second.batch(&mut others, &job, 0..3, ready, record, |_| Ok(()))).unwrap();
            assert_eq!(out, [0, 1, 2]);
            assert!(others[1..].iter().all(Vec::is_empty));
            assert_eq!(POOL.receipt().live, reserved);
            drop(paused);
            assert!(WATERMARK.idle());
            assert_eq!(POOL.receipt().live, 0);
            let out = block_on(second.batch(&mut others, &job, 3..16, ready, record, |_| Ok(()))).unwrap();
            assert_eq!(out, (3..16).collect::<Vec<_>>());
            assert!(WATERMARK.idle());
            assert_eq!(POOL.receipt().live, 0);
        });
    }

    #[test]
    fn head_advances_under_pressure_then_reuses_drained_worker_up_to_the_replay_seam() {
        const LIMIT: usize = 1 << 20;
        static POOL: Pool = Pool::new(LIMIT);
        with_job(|job| {
            let mut shards = schedule(8..22, |bytes| POOL.acquire(&[(Mux, bytes)], LIMIT));
            let mut lanes = vec![Vec::new(); 3];
            let mut done = 0_u64;
            let mut advance = |n| {
                done += n;
                Ok(())
            };
            let held = POOL.acquire(&[(Mux, LIMIT)], LIMIT).unwrap();
            let mut out = block_on(shards.batch(&mut lanes, &job, 8..12, ready, record, &mut advance)).unwrap();
            assert_eq!(lanes[0], out);
            assert!(lanes[1..].iter().all(Vec::is_empty));
            drop(held);
            out.extend(block_on(shards.batch(&mut lanes, &job, 12..14, ready, record, &mut advance)).unwrap());
            assert!(lanes[0].contains(&20), "the previous head can take the short last group before the next mux batch");
            assert!(POOL.receipt().live > 0);
            out.extend(block_on(shards.batch(&mut lanes, &job, 14..22, ready, record, &mut advance)).unwrap());
            assert_eq!(out, (8..22).collect::<Vec<_>>());
            let mut submitted: Vec<_> = lanes.into_iter().flatten().collect();
            submitted.sort_unstable();
            assert_eq!(submitted, out);
            assert_eq!(done, out.len() as u64);
            assert_eq!(POOL.receipt().live, 0);
        });
    }

    #[test]
    fn oversized_future_packet_replays_credited_prefixes_only_on_the_head() {
        static POOL: Pool = Pool::new(1 << 20);
        with_job(|job| {
            let mut shards = schedule(0..10, |bytes| POOL.acquire(&[(Mux, bytes)], usize::MAX));
            let mut lanes = vec![Vec::new(); 3];
            let mut done = 0_u64;
            let encode = |seen: &mut Vec<u64>, frame: &u64, k| {
                let (k, size) = record(seen, frame, k)?;
                Ok((k, if k == 5 { usize::MAX } else { size }))
            };
            let mut advance = |n| {
                done += n;
                Ok(())
            };
            let mut out = block_on(shards.batch(&mut lanes, &job, 0..2, ready, encode, &mut advance)).unwrap();
            assert!(lanes[1].contains(&4) && lanes[1].contains(&5));
            assert_eq!(POOL.receipt().live, 0);
            out.extend(block_on(shards.batch(&mut lanes, &job, 2..10, ready, encode, &mut advance)).unwrap());
            assert_eq!(out, (0..10).collect::<Vec<_>>());
            assert_eq!(lanes[0], out);
            assert_eq!(done, out.len() as u64);
        });
    }

    #[test]
    fn queued_drain_cancellation_and_abandoned_render_return_all_mux_credits() {
        static POOL: Pool = Pool::new(1 << 20);
        with_job(|job| {
            let make = || schedule(0..12, |bytes| POOL.acquire(&[(Mux, bytes)], usize::MAX));
            let mut shards = make();
            let mut lanes = vec![Vec::new(); 3];
            block_on(shards.batch(&mut lanes, &job, 0..4, ready, record, |_| Ok(()))).unwrap();
            assert!(POOL.receipt().live > 0);
            let cancel = |n| {
                assert_eq!(n, 0);
                Err(ExportError::Cancelled)
            };
            let result = block_on(shards.batch(&mut lanes, &job, 4..5, ready, record, cancel));
            assert!(matches!(result, Err(ExportError::Cancelled)));
            assert_eq!(POOL.receipt().live, 0);

            let mut shards = make();
            block_on(shards.batch(&mut lanes, &job, 0..1, ready, record, |_| Ok(()))).unwrap();
            let retained = POOL.receipt().live;
            let mut paused = Box::pin(shards.batch(&mut lanes, &job, 1..2, |_| pending::<Vec<u64>>(), record, |_| Ok(())));
            assert!(paused.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            assert!(POOL.receipt().live > retained);
            drop(paused);
            assert_eq!(POOL.receipt().live, 0);
            assert!(block_on(shards.batch(&mut lanes, &job, 1..2, ready, record, |_| Ok(()))).is_err());
        });
    }

    #[test]
    fn no_partial_batch_after_a_range_error_short_render_or_future_worker_error() {
        static POOL: Pool = Pool::new(1 << 20);
        with_job(|job| {
            let make = || schedule(0..12, |bytes| POOL.acquire(&[(Mux, bytes)], usize::MAX));
            let mut lanes = vec![Vec::new(); 3];
            let crossed = block_on(make().batch(&mut lanes, &job, 0..13, ready, record, |_| Ok(())));
            assert!(matches!(crossed, Err(ExportError::Encode(_))));
            let short = |_: Vec<u64>| ready(Vec::new());
            let result = block_on(make().batch(&mut lanes, &job, 0..2, short, record, |_| Ok(())));
            assert!(matches!(result, Err(ExportError::Encode(_))));
            assert!(lanes.iter().all(Vec::is_empty));
            let fail = |seen: &mut Vec<u64>, frame: &u64, k| {
                if k == 5 { Err(ExportError::Encode("future packet failed".into())) } else { record(seen, frame, k) }
            };
            let mut shards = make();
            let result = block_on(shards.batch(&mut lanes, &job, 0..2, ready, fail, |_| Ok(())));
            assert!(matches!(result, Err(ExportError::Encode(why)) if why == "future packet failed"));
            assert_eq!(POOL.receipt().live, 0);
        });
    }
}
