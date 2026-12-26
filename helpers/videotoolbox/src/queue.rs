//! A delay is the maximum number of pictures still owed after a frame reply.
//! It is independent of both the exchange slot count and codec reordering.
#[derive(Clone, Copy, Debug)]
pub struct Queue(Option<u8>);

impl Queue {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        let Some(value) = value else { return Ok(Self(None)) };
        match value.parse::<u8>() {
            Ok(n @ 1..=8) => Ok(Self(Some(n))),
            _ => Err("EFFECTCRAFT_VT_ASYNC_DEPTH must be 1..8".into()),
        }
    }

    pub fn delay(self) -> u64 {
        u64::from(self.0.unwrap_or(4))
    }

    // Allow the next submission even if VT holds every delayed source.
    pub fn threshold(self) -> Option<i32> {
        self.0.map(|depth| i32::from(depth) + 1)
    }

    /// Index of the last picture we must have before replying. Frame zero
    /// carries the codec configuration and always has to be available.
    pub fn required(self, submitted: u64) -> Option<u64> {
        if submitted == 1 { Some(0) } else { submitted.checked_sub(self.delay() + 1) }
    }

    pub fn force_through(self, submitted: u64, returned: u64) -> Option<u64> {
        self.required(submitted).filter(|&index| self.0.is_none() || returned <= index)
    }

    pub fn check(self, submitted: u64, returned: u64) -> Result<(), String> {
        if returned > submitted || self.required(submitted).is_some_and(|index| returned <= index) {
            return Err(format!("VideoToolbox returned {returned} samples for {submitted} pictures at delay {}", self.delay()));
        }
        Ok(())
    }
}

/// Only a threshold refusal is recoverable (Ok(None)). Never spin waiting for
/// a buffer that the driver might retain until the next frame or a flush.
pub fn acquire<T>(
    outstanding: std::ops::Range<u64>,
    mut take: impl FnMut() -> Result<Option<T>, String>,
    ready: impl FnOnce() -> u64,
    mut complete: impl FnMut(Option<u64>) -> Result<(), String>,
) -> Result<T, String> {
    if let Some(buffer) = take()? {
        return Ok(buffer);
    }
    if !outstanding.is_empty() {
        // Skip callbacks already queued since the last reply. Only make a
        // prefix call if there is younger work to keep in flight.
        let oldest =
            outstanding.start.checked_add(ready()).filter(|&i| i <= outstanding.end).ok_or("VideoToolbox returned more callbacks than submitted pictures")?;
        if outstanding.end - oldest > 1 {
            complete(Some(oldest))?;
            if let Some(buffer) = take()? {
                return Ok(buffer);
            }
        }
        // A callback need not release its source. Preserve the full drain
        // fallback, even if all callbacks have arrived already.
        complete(None)?;
        if let Some(buffer) = take()? {
            return Ok(buffer);
        }
    }
    Err("VideoToolbox IOSurface pool exhausted".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn only_retry_once_without_a_useful_prefix() {
        let mut attempts = 0;
        let mut take = || {
            attempts += 1;
            Ok::<Option<()>, String>(None)
        };
        assert!(acquire(0..0, &mut take, || unreachable!(), |_| panic!("no work")).is_err());
        assert!(acquire(0..2, &mut take, || 1, |_| Ok(())).is_err());
        assert_eq!(attempts, 3);
        let mut order = [None, Some(42)].into_iter();
        assert_eq!(acquire(0..1, || Ok(order.next().unwrap()), || 0, |_| Ok(())).unwrap(), 42);
        assert_eq!(acquire(0..1, || Ok(None::<()>), || 0, |_| Err("driver".into())).unwrap_err(), "driver");
        assert_eq!(acquire::<()>(0..1, || Err("allocation".into()), || unreachable!(), |_| panic!("fatal")).unwrap_err(), "allocation");
    }

    #[test]
    fn pressure_preserves_younger_work_unless_the_driver_holds_sources() {
        for ready in 0..=8 {
            for release in [2, 3, 4] {
                let mut attempts = 0;
                let mut calls = Vec::new();
                let result = acquire(
                    19..27,
                    || {
                        attempts += 1;
                        Ok((attempts == release).then_some(()))
                    },
                    || ready,
                    |until| {
                        calls.push(until);
                        Ok(())
                    },
                );
                let prefix = ready < 7;
                let mut expected = Vec::new();
                if prefix {
                    expected.push(Some(19 + ready));
                }
                if !prefix || release > 2 {
                    expected.push(None);
                }
                assert_eq!(calls, expected);
                assert_eq!(attempts, calls.len() + 1);
                assert_eq!(result.is_ok(), attempts == release);
            }
        }
        let err = acquire::<()>(
            19..27,
            || Ok(None),
            || 0,
            |until| {
                assert!(until.is_some(), "driver errors must not trigger a full retry");
                Err("driver".into())
            },
        );
        assert_eq!(err.unwrap_err(), "driver");
        assert!(acquire::<()>(19..27, || Ok(None), || 9, |_| unreachable!()).is_err());
    }

    // One of D+1 surfaces stays retained. Model a pipelined device that
    // accepts one input per tick and releases sources at callback time.
    fn pressure_wall(prefix: bool, produce: u64, latency: u64) -> u64 {
        use std::cell::Cell;
        let now = Cell::new(0);
        let mut due = VecDeque::<u64>::new();
        let mut returned = 0;
        for index in 0..240 {
            now.set(now.get() + produce);
            acquire(
                returned..index,
                || Ok((due.len() < 8 || due[0] <= now.get()).then_some(())),
                || if prefix { 0 } else { due.len() as u64 },
                |until| {
                    let last = until.unwrap_or(index - 1);
                    now.set(now.get().max(due[(last - returned) as usize]));
                    Ok(())
                },
            )
            .unwrap();
            due.push_back(now.get() + latency);
            if index == 0 {
                now.set(due[0]);
            }
            while due.pop_front_if(|t| *t <= now.get()).is_some() {
                returned += 1;
            }
            assert!(due.len() <= 8);
        }
        due.back().copied().unwrap_or(now.get())
    }

    #[test]
    fn partial_completion_only_helps_when_pool_pressure_exposes_latency() {
        let full = pressure_wall(false, 1, 12);
        let prefix = pressure_wall(true, 1, 12);
        eprintln!("depth 8, one retained surface, 240 pictures, latency 12 including tail: full {full}, prefix {prefix} ticks");
        assert!(prefix < full);
        for latency in [0, 1, 4, 8] {
            assert_eq!(pressure_wall(false, 1, latency), pressure_wall(true, 1, latency));
        }
        assert_eq!(pressure_wall(false, 12, 12), pressure_wall(true, 12, 12));
    }

    #[test]
    fn callbacks_must_cover_the_first_frame_and_the_delayed_prefix() {
        for depth in 1..=8 {
            let queue = Queue::parse(Some(&depth.to_string())).unwrap();
            assert!(queue.check(1, 0).is_err());
            assert!(queue.check(1, 2).is_err());
            for submitted in 1_u64..70 {
                let returned = submitted.saturating_sub(queue.delay()).max(1);
                queue.check(submitted, returned).unwrap();
                assert_eq!(queue.force_through(submitted, returned), None);
                if returned > 1 {
                    assert!(queue.check(submitted, returned - 1).is_err());
                    assert_eq!(queue.force_through(submitted, returned - 1), Some(returned - 1));
                }
            }
        }
        for invalid in ["0", "9", "", "-1", "256"] {
            assert!(Queue::parse(Some(invalid)).is_err());
        }
    }

    // A pipelined device can start a picture each tick, with a fixed
    // submit-to-callback latency. No artificial charge for a completion call.
    fn wall(queue: Queue, produce: u64, latency: u64) -> (u64, usize) {
        let mut due = VecDeque::new();
        let (mut now, mut returned, mut forced) = (0, 0, 0);
        for submitted in 1..=240 {
            now += produce;
            due.push_back(now + latency);
            if let Some(limit) = queue.threshold() {
                assert!(due.len() <= limit as usize);
            }
            while due.pop_front_if(|t| *t <= now).is_some() {
                returned += 1;
            }
            if let Some(index) = queue.force_through(submitted, returned) {
                forced += 1;
                while returned <= index {
                    now = now.max(due.pop_front().unwrap());
                    returned += 1;
                }
            }
            queue.check(submitted, returned).unwrap();
        }
        assert_eq!(returned + due.len() as u64, 240);
        (due.back().copied().unwrap_or(now), forced)
    }

    #[test]
    fn overlap_helps_only_when_delayed_work_is_exposed() {
        let control = Queue::parse(None).unwrap();
        let deep = Queue::parse(Some("8")).unwrap();
        let (base, _) = wall(control, 1, 8);
        let (candidate, _) = wall(deep, 1, 8);
        eprintln!("240 pictures, producer 1 tick, latency 8 ticks, including tail: control {base}, deep {candidate} ticks");
        assert!(candidate < base);
        for latency in [0, 1, 4] {
            let (base, forced) = wall(control, 8, latency);
            let (candidate, fewer) = wall(deep, 8, latency);
            assert_eq!(candidate, base);
            assert!(fewer < forced);
        }
    }
}
