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
pub fn acquire<T>(pending: u64, mut take: impl FnMut() -> Result<Option<T>, String>, complete: impl FnOnce() -> Result<(), String>) -> Result<T, String> {
    if let Some(buffer) = take()? {
        return Ok(buffer);
    }
    if pending != 0 {
        complete()?;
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
    fn only_retry_pressure_once_and_only_when_completion_can_help() {
        let mut attempts = 0;
        let mut take = || {
            attempts += 1;
            Ok::<Option<()>, String>(None)
        };
        assert!(acquire(0, &mut take, || panic!("no work")).is_err());
        assert!(acquire(2, &mut take, || Ok(())).is_err());
        assert_eq!(attempts, 3);
        let mut order = [None, Some(42)].into_iter();
        assert_eq!(acquire(1, || Ok(order.next().unwrap()), || Ok(())).unwrap(), 42);
        assert_eq!(acquire(1, || Ok(None::<()>), || Err("driver".into())).unwrap_err(), "driver");
        assert_eq!(acquire::<()>(1, || Err("allocation".into()), || panic!("fatal")).unwrap_err(), "allocation");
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
