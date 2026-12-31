//! Pull planner for ordered movie work. One worker per stage, with overlap
//! between stages. The caller owns the buffers and must drain workers before
//! dropping the planner (also on cancellation). No worker waits on the pool.

use super::{Permit, Stage, try_acquire_set};
use crate::admission::next_group_end;

const PATH: [Stage; 5] = [Stage::Decode, Stage::Composite, Stage::Convert, Stage::Encode, Stage::Mux];

/// Storage for one producer's outputs, including work in flight and inputs
/// still in use by the next worker. Include scratch in the byte estimate.
#[derive(Clone, Copy)]
pub struct Queue {
    pub slots: usize,
    pub bytes_per_slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    pub stage: Stage,
    pub frame: u64,
    /// After writing this picture, advance the same continuous audio encoder
    /// to this exclusive frame boundary before acknowledging the mux work.
    /// Use the exact span end at the last boundary.
    pub audio_until: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidBudget,
    Pressure,
    UnexpectedCompletion,
}

pub struct Planner<P = Permit> {
    _permit: P,
    total: u64,
    capacity: [u64; 4],
    completed: [u64; 5],
    active: [Option<Work>; 5],
    audio_group: Option<u64>,
    next_audio: Option<u64>,
    failed: bool,
}

impl Planner {
    /// Reserve decode, composite, convert and encode queues in that order,
    /// plus one mux writer including audio storage. Pass the original mix
    /// group size, or None for silent movies. Retry only on pressure.
    pub fn reserve(total: u64, queues: [Queue; 4], mux_bytes: usize, audio_group: Option<u64>) -> Result<Self, Error> {
        Self::new(total, queues, mux_bytes, audio_group, try_acquire_set)
    }

    fn new(
        total: u64,
        queues: [Queue; 4],
        mux_bytes: usize,
        audio_group: Option<u64>,
        acquire: impl FnOnce(&[(Stage, usize)]) -> Option<Permit>,
    ) -> Result<Self, Error> {
        if mux_bytes == 0 || audio_group == Some(0) {
            return Err(Error::InvalidBudget);
        }
        let mut request = [(Stage::Mux, mux_bytes); 5];
        for (i, queue) in queues.iter().enumerate() {
            let bytes = queue.slots.checked_mul(queue.bytes_per_slot).filter(|&n| n > 0).ok_or(Error::InvalidBudget)?;
            request[i] = (PATH[i], bytes);
        }
        Ok(Self {
            _permit: acquire(&request).ok_or(Error::Pressure)?,
            total,
            capacity: queues.map(|queue| queue.slots as u64),
            completed: [0; 5],
            active: [None; 5],
            audio_group,
            next_audio: audio_group.and_then(|group| next_group_end(0, total, group)),
            failed: false,
        })
    }
}

impl<P> Planner<P> {
    /// Streaming MP4 already reserves its entire window. The GPU fuses
    /// decode and composite into conversion, so the first observable work
    /// is taking a packed picture. A window never crosses a mix boundary.
    pub(crate) fn packed(window: P, frames: std::ops::Range<u64>, next_audio: Option<u64>) -> Self {
        let (start, end) = (frames.start, frames.end);
        Self {
            _permit: window,
            total: end,
            capacity: [1; 4],
            completed: [end, end, start, start, start],
            active: [None; 5],
            audio_group: None,
            next_audio: next_audio.filter(|&at| at == end),
            failed: false,
        }
    }

    /// Prefer draining downstream. None means wait for a completion or check
    /// finished(). A dispatch reserves its output before the worker starts.
    pub fn dispatch(&mut self) -> Result<Option<Work>, Error> {
        if self.failed {
            return Err(Error::UnexpectedCompletion);
        }
        for (i, &stage) in PATH.iter().enumerate().rev() {
            let frame = self.completed[i];
            let ready = if i == 0 { self.total } else { self.completed[i - 1] };
            if self.active[i].is_some() || frame == ready {
                continue;
            }
            // A consumer starting does not free its input.
            if i < self.capacity.len() && frame - self.completed[i + 1] >= self.capacity[i] {
                continue;
            }
            let audio_until = self.next_audio.filter(|&end| stage == Stage::Mux && frame + 1 == end);
            let work = Work { stage, frame, audio_until };
            self.active[i] = Some(work);
            return Ok(Some(work));
        }
        Ok(None)
    }

    /// Report the observed result. A stale, missing or wrong frame poisons
    /// this plan permanently. On worker error abandon the export.
    pub fn complete(&mut self, result: Work) -> Result<(), Error> {
        let Some(i) = self.active.iter().position(|work| *work == Some(result)) else {
            self.failed = true;
            return Err(Error::UnexpectedCompletion);
        };
        if self.failed {
            return Err(Error::UnexpectedCompletion);
        }
        self.active[i] = None;
        self.completed[i] += 1;
        if let Some(end) = result.audio_until {
            self.next_audio = self.audio_group.and_then(|group| next_group_end(end, self.total, group));
        }
        Ok(())
    }

    pub fn finished(&self) -> bool {
        !self.failed && self.completed[PATH.len() - 1] == self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credits::Pool;

    const ONE: Queue = Queue { slots: 1, bytes_per_slot: 8 };

    fn plan(pool: &'static Pool, total: u64, queues: [Queue; 4], group: Option<u64>) -> Planner {
        Planner::new(total, queues, 8, group, |request| pool.acquire(request, usize::MAX)).unwrap()
    }

    #[test]
    fn stalled_mux_eventually_blocks_decode_and_releases_only_one_slot() {
        static POOL: Pool = Pool::new(4096);
        let mut p = plan(&POOL, 8, [ONE; 4], None);
        let mut stalled = None;
        let mut decoded = 0;
        while let Some(work) = p.dispatch().unwrap() {
            assert_eq!(work.audio_until, None);
            if work.stage == Stage::Mux {
                assert!(stalled.replace(work).is_none());
            } else {
                decoded += u64::from(work.stage == Stage::Decode);
                p.complete(work).unwrap();
            }
        }
        assert_eq!(decoded, p.capacity.iter().sum::<u64>());
        assert!(!p.finished());
        p.complete(stalled.unwrap()).unwrap();
        let encode = p.dispatch().unwrap().unwrap();
        assert_eq!(encode.stage, Stage::Encode);
        assert_eq!(p.dispatch(), Ok(None));
        p.complete(encode).unwrap();
        assert_eq!(p.dispatch().unwrap().unwrap().stage, Stage::Mux);
    }

    #[test]
    fn overlapping_workers_drain_in_order_and_mix_the_short_tail_once() {
        static POOL: Pool = Pool::new(4096);
        let mut p = plan(&POOL, 11, [ONE, Queue { slots: 3, ..ONE }, ONE, Queue { slots: 2, ..ONE }], Some(4));
        let mut active = Vec::new();
        let mut audio = Vec::new();
        let mut pictures = Vec::new();
        let mut overlap = false;
        while !p.finished() {
            while let Some(work) = p.dispatch().unwrap() {
                active.push(work);
            }
            overlap |= active.len() > 1;
            let done = active.pop().expect("a nonempty plan must make progress");
            if done.stage == Stage::Mux {
                pictures.push(done.frame);
                audio.extend(done.audio_until);
            } else {
                assert!(done.audio_until.is_none());
            }
            p.complete(done).unwrap();
        }
        assert!(overlap && active.is_empty());
        assert_eq!(pictures, (0..11).collect::<Vec<_>>());
        assert_eq!(audio, [4, 8, 11]);
        assert_eq!(p.dispatch(), Ok(None));
    }

    #[test]
    fn wrong_or_repeated_completions_fail_closed() {
        for duplicate in [false, true] {
            static POOL: Pool = Pool::new(4096);
            let mut p = plan(&POOL, 2, [ONE; 4], None);
            let work = p.dispatch().unwrap().unwrap();
            if duplicate {
                p.complete(work).unwrap();
            }
            let frame = if duplicate { work.frame } else { work.frame + 1 };
            assert_eq!(p.complete(Work { frame, ..work }), Err(Error::UnexpectedCompletion));
            assert!(p.dispatch().is_err());
            assert!(!p.finished());
        }
    }

    #[test]
    fn mux_cannot_skip_audio_and_publish_the_last_frame() {
        static POOL: Pool = Pool::new(128);
        let mut p = plan(&POOL, 1, [ONE; 4], Some(8));
        while let Some(work) = p.dispatch().unwrap() {
            if work.stage == Stage::Mux {
                assert_eq!(p.complete(Work { audio_until: None, ..work }), Err(Error::UnexpectedCompletion));
                assert!(p.complete(work).is_err());
                assert!(!p.finished());
                return;
            }
            p.complete(work).unwrap();
        }
        panic!("never reached mux");
    }

    #[test]
    fn all_queues_fit_together_or_none_are_held() {
        static POOL: Pool = Pool::new(40);
        let reserve = |slots| Planner::new(10, [Queue { slots, ..ONE }; 4], 8, None, |request| POOL.acquire(request, usize::MAX));
        assert_eq!(reserve(0).err(), Some(Error::InvalidBudget));
        assert_eq!(reserve(usize::MAX).err(), Some(Error::InvalidBudget));
        assert_eq!(reserve(2).err(), Some(Error::Pressure));
        assert_eq!(POOL.receipt().live, 0);
        let mut p = reserve(1).unwrap();
        assert!(p.dispatch().unwrap().is_some());
        assert_eq!(reserve(1).err(), Some(Error::Pressure));
        drop(p);
        assert!(reserve(1).is_ok());
    }
}
