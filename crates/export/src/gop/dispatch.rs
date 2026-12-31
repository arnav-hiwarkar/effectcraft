//! A worker is leased until the end of its group. Finished groups may
//! still be queued for the muxer when the worker gets a new lease.
use std::collections::VecDeque;
use std::task::Poll;

use crate::{ExportError, Result};

pub(super) fn incomplete() -> ExportError {
    ExportError::Encode("incomplete or out-of-order closed GOP batch".into())
}

pub(super) struct Dispatch {
    /// Next picture on each unfinished encoder, including a partially
    /// committed head with no remaining queued packets.
    cursor: Vec<Option<u64>>,
    idle: VecDeque<usize>,
    unassigned: u64,
    end: u64,
    interval: u64,
    cuts: Option<crate::cuts::Cuts>,
}

impl Dispatch {
    pub(super) fn new(start: u64, end: u64, interval: u64, count: usize, cuts: Option<crate::cuts::Cuts>) -> Self {
        Self { cursor: vec![None; count], idle: (0..count).collect(), unassigned: start, end, interval, cuts }
    }

    pub(super) fn head(&mut self, k: u64) -> Result<usize> {
        if let Some(worker) = self.cursor.iter().position(|&next| next == Some(k)) {
            return Ok(worker);
        }
        if k != self.unassigned {
            return Err(incomplete());
        }
        let worker = self.idle.front().copied().ok_or_else(incomplete)?;
        self.claim(worker)?.ok_or_else(incomplete)?;
        Ok(worker)
    }

    /// Finish the earliest unfinished groups first, then start new ones.
    /// Snapshot candidates so a full packet queue can be skipped without
    /// changing the encoder's state or consuming a group.
    pub(super) fn candidates(&self, head: usize) -> Vec<usize> {
        let mut workers: Vec<_> = (0..self.cursor.len()).filter(|&i| i != head && self.cursor[i].is_some()).collect();
        workers.sort_unstable_by_key(|&i| self.cursor[i]);
        if self.unassigned < self.end {
            workers.extend(&self.idle);
        }
        workers
    }

    /// Only claim after obtaining a storage permit. A refusal must leave
    /// the next group available to the mux head.
    pub(super) fn claim(&mut self, worker: usize) -> Result<Option<u64>> {
        if let Some(index) = self.cursor[worker] {
            return Ok(Some(index));
        }
        if self.unassigned >= self.end {
            return Ok(None);
        }
        let pos = self.idle.iter().position(|&i| i == worker).ok_or_else(incomplete)?;
        self.idle.remove(pos);
        let index = self.unassigned;
        self.unassigned = match &self.cuts {
            Some(cuts) => cuts.after(index).ok_or_else(incomplete)?.min(self.end),
            None => index.saturating_add(self.interval).min(self.end),
        };
        self.cursor[worker] = Some(index);
        Ok(Some(index))
    }

    pub(super) fn advance(&mut self, worker: usize, index: u64) -> Result<()> {
        if self.cursor[worker] != Some(index) || index >= self.end {
            return Err(incomplete());
        }
        let next = index + 1;
        if crate::cuts::Cuts::finished(self.cuts.as_ref(), next, self.end, self.interval) {
            self.cursor[worker] = None;
            self.idle.push_back(worker);
        } else {
            self.cursor[worker] = Some(next);
        }
        Ok(())
    }
}

/// Poll speculative work on the caller, which owns the potentially !Send
/// render future. Always join the borrowed head encoder before yielding.
/// If a render suspends, resume that same future without another submission.
pub(super) async fn alongside<T: Send, U>(head: impl FnOnce() -> Result<T> + Send, ahead: impl Future<Output = Result<U>>) -> Result<(T, U)> {
    let mut ahead = std::pin::pin!(ahead);
    let mut packet = None;
    let mut task = Some(head);
    std::future::poll_fn(|cx| {
        let polled = if let Some(run) = task.take() {
            let mut result = None;
            let slot = &mut result;
            let polled = rayon::in_place_scope(|scope| {
                scope.spawn(move |_| *slot = Some(run()));
                ahead.as_mut().poll(cx)
            });
            packet = Some(result.ok_or_else(incomplete)??);
            polled
        } else {
            ahead.as_mut().poll(cx)
        };
        match polled {
            Poll::Pending => Poll::Pending,
            Poll::Ready(value) => Poll::Ready(Ok((packet.take().ok_or_else(incomplete)?, value?))),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Waker};

    use super::*;

    #[test]
    fn a_pending_refill_yields_with_the_head_joined_and_never_resubmits_it() {
        let mut submitted = Vec::new();
        let mut pending = true;
        let refill = std::future::poll_fn(|cx| {
            if std::mem::take(&mut pending) {
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(Ok(8))
            }
        });
        let mut future = Box::pin(alongside(
            || {
                submitted.push(4);
                Ok(4)
            },
            refill,
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(future.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(future.as_mut().poll(&mut cx), Poll::Ready(Ok((4, 8)))));
        drop(future);
        assert_eq!(submitted, [4]);

        let failed = || Err::<(), _>(ExportError::Cancelled);
        let mut future = std::pin::pin!(alongside(failed, std::future::pending::<Result<()>>()));
        assert!(matches!(future.as_mut().poll(&mut cx), Poll::Ready(Err(ExportError::Cancelled))));
    }
}
