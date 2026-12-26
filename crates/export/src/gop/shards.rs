//! A rolling window over the existing round-robin closed GOP encoders.
//! Each worker owns at most one undrained group. The head never has to
//! publish to a queue occupied by later pictures.
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::Ordering;

use rayon::prelude::*;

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
    interval: u64,
    slot: usize,
    acquire: fn(usize) -> Option<Permit>,
}

struct Pass {
    indices: Vec<u64>,
    // The first picture has its own slot in the mux batch. Only future
    // pictures need these permits, in order starting at indices[1].
    permits: Vec<Permit>,
    growth: Option<budget::Growth>,
}

impl Pass {
    fn encode<E: Send, F: Send, P: Send>(
        &self,
        encoders: &mut [E],
        head: usize,
        job: &Cx<'_>,
        frames: Vec<F>,
        encode: &(impl Fn(&mut E, &F, u64) -> Result<(P, usize)> + Sync),
    ) -> Result<Vec<(P, usize)>> {
        cancelled(job)?;
        if frames.len() != self.indices.len() {
            return Err(incomplete());
        }
        // Wrap around to workers whose previous GOPs have drained. Indexed
        // collect preserves submission order regardless of completion order.
        let (before, after) = encoders.split_at_mut(head);
        job.timed(Stage::Encode, || {
            catch_encode(|| {
                after
                    .par_iter_mut()
                    .chain(before.par_iter_mut())
                    .zip(frames)
                    .zip(self.indices.par_iter().copied())
                    .map(|((encoder, frame), index)| {
                        cancelled(job)?;
                        encode(encoder, &frame, index)
                    })
                    .collect::<Result<Vec<_>>>()
            })
        })?
    }
}

impl Plan {
    fn lane(&self, k: u64, count: usize) -> usize {
        ((k - self.run.start) / self.interval % count as u64) as usize
    }

    fn pass<P>(&self, k: u64, head: usize, cap: usize, batch: &Batch<'_, Receipt<P>>) -> Pass {
        let mut pass = Pass { indices: vec![k], permits: Vec::new(), growth: None };
        let count = batch.ready.len();
        let mut start = k - k % self.interval;
        let mut slots = 0;
        for offset in 1..count.min(cap) {
            let queue = &batch.ready[(head + offset) % count];
            // Independently bound metadata even for tiny compressed packets.
            if queue.len() >= 256 || queue.len() as u64 >= self.interval {
                break;
            }
            start = start.saturating_add(self.interval);
            let next = start.saturating_add(queue.len() as u64);
            if next >= self.run.end {
                break;
            }
            if offset == 1 {
                let Some(growth) = batch.buffered.reserve() else { break };
                slots = batch.buffered.remaining(&growth) / self.slot;
                pass.growth = Some(growth);
            }
            if offset > slots {
                break;
            }
            let Some(permit) = (self.acquire)(self.slot) else { break };
            pass.permits.push(permit);
            pass.indices.push(next);
        }
        if pass.permits.is_empty() {
            pass.growth = None;
        }
        pass
    }
}

pub(super) struct Shards<P> {
    plan: Plan,
    next: Option<u64>,
    ready: Vec<VecDeque<Receipt<P>>>,
    buffered: budget::Queued,
    /// On oversize, only the current encoder is still at the mux position.
    head_only: Option<usize>,
    /// Prefixes already counted by progress before abandoning lookahead.
    credited: Vec<Range<u64>>,
}

fn cancelled(job: &Cx<'_>) -> Result<()> {
    if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) { Err(ExportError::Cancelled) } else { Ok(()) }
}

fn incomplete() -> ExportError {
    ExportError::Encode("incomplete or out-of-order closed GOP batch".into())
}

impl<P: Send> Shards<P> {
    pub(super) fn new(run: Range<u64>, interval: u64, count: usize, w: u32, h: u32) -> Self {
        // Admission estimate only. The encoder owns its transient output. A
        // packet may enter the reorder queue only if its capacity really fits.
        let slot = (w as usize).saturating_mul(h as usize).saturating_mul(4).saturating_add(64 << 10);
        Self {
            next: Some(run.start),
            plan: Plan { run, interval, slot, acquire: |bytes| credits::try_acquire(Mux, bytes) },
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
        if self.next.take() != Some(range.start) || range.start > end || end > plan.run.end {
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
            let count = encoders.len();
            job.timed(Stage::Encode, || {
                catch_encode(|| -> Result<()> {
                    for (k, frame) in range.zip(frames) {
                        cancelled(job)?;
                        out.push(encode(&mut encoders[plan.lane(k, count)], &frame, k)?.0);
                    }
                    Ok(())
                })
            })??;
            progress(out.len() as u64)?;
        } else {
            for k in range {
                cancelled(job)?;
                let count = encoders.len();
                let head = self.head_only.unwrap_or_else(|| plan.lane(k, count));
                if let Some(receipt) = batch.ready[head].pop_front() {
                    if receipt.index != k {
                        return Err(incomplete());
                    }
                    out.push(receipt.packet);
                    batch.buffered.consume(receipt.permit.bytes(Mux));
                    continue;
                }
                let cap = if self.head_only.is_some() { 1 } else { job.cpu_cap().unwrap_or(count) };
                let pass = plan.pass(k, head, cap, &batch);
                let frames = render(pass.indices.clone()).await;
                let mut packets = pass.encode(encoders, head, job, frames, &encode)?.into_iter();
                let Pass { indices, permits, growth } = pass;
                cancelled(job)?;
                out.push(packets.next().ok_or_else(incomplete)?.0);
                let mut encoded = u64::from(!self.credited.iter().any(|prefix| prefix.contains(&k)));
                let charge = |size: usize| size.saturating_add(size_of::<Receipt<P>>());
                if packets.as_slice().iter().any(|(_, size)| charge(*size) > plan.slot) {
                    // Never drop one packet and later resume its advanced worker.
                    // Finish this GOP on the head and keep that encoder through
                    // the run. Prior outstanding prefixes will be made again.
                    drop(packets);
                    drop(permits);
                    for queue in batch.ready.iter_mut() {
                        if let (Some(first), Some(last)) = (queue.front(), queue.back()) {
                            self.credited.push(first.index..last.index + 1);
                        }
                        queue.clear();
                    }
                    batch.buffered.clear();
                    self.head_only = Some(head);
                    log::debug!(target: "effectcraft_export", "GOP packet exceeded lookahead reservation at frame {k}, continuing on the head encoder");
                } else {
                    for (j, (((packet, size), index), mut permit)) in packets.zip(indices.into_iter().skip(1)).zip(permits).enumerate() {
                        let bytes = charge(size);
                        permit.shrink_to(Mux, bytes);
                        batch.ready[(head + j + 1) % count].push_back(Receipt { index, packet, permit });
                        batch.buffered.add(bytes);
                        encoded += 1;
                    }
                }
                drop(growth);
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
