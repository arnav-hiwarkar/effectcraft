//! A delay is the maximum number of pictures still owed after a frame reply.
//! It is independent of both the exchange slot count and codec reordering.
#[derive(Clone, Copy, Debug)]
pub enum Queue {
    Legacy,
    // Same delay and optional session pool as Legacy. Callback deadlines,
    // receipts and exact probe reuse do not require a pool threshold.
    Standard,
    Fixed(u8),
    Auto(u8),
}

impl Queue {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        let Some(value) = value else { return Ok(Self::Standard) };
        if value == "legacy" {
            return Ok(Self::Legacy);
        }
        if value == "auto" {
            return Ok(Self::Auto(8));
        }
        match value.parse::<u8>() {
            Ok(n @ 1..=8) => Ok(Self::Fixed(n)),
            _ => Err("EFFECTCRAFT_VT_ASYNC_DEPTH must be legacy, auto or 1..8".into()),
        }
    }

    // Reserve one extra source for submission. This bounds active plane
    // bytes only. CoreVideo pitch, packets and driver memory are separate.
    pub fn for_picture(self, bytes: usize) -> Result<Self, String> {
        let Self::Auto(max) = self else { return Ok(self) };
        let sources = (128_usize << 20).checked_div(bytes).unwrap_or(0);
        if sources < 2 {
            return Err("VT auto depth needs room for two active sources in 128 MiB".into());
        }
        Ok(Self::Auto((sources - 1).min(usize::from(max)) as u8))
    }

    pub fn delay(self) -> u64 {
        match self {
            Self::Legacy | Self::Standard => 4,
            Self::Fixed(n) | Self::Auto(n) => u64::from(n),
        }
    }

    // Allow the next submission even if VT holds every delayed source.
    pub fn threshold(self) -> Option<i32> {
        match self {
            Self::Legacy | Self::Standard => None,
            Self::Fixed(n) | Self::Auto(n) => Some(i32::from(n) + 1),
        }
    }

    pub fn tracks_callbacks(self) -> bool {
        !matches!(self, Self::Legacy)
    }

    /// Index of the last picture we must have before replying. Frame zero
    /// carries the codec configuration and always has to be available.
    pub fn required(self, submitted: u64) -> Option<u64> {
        if submitted == 1 { Some(0) } else { submitted.checked_sub(self.delay() + 1) }
    }

    pub fn force_through(self, submitted: u64, returned: u64) -> Option<u64> {
        self.required(submitted).filter(|&index| !self.tracks_callbacks() || returned <= index)
    }

    // Snapshot the callback queue only when the last reply did not already
    // satisfy this deadline. Validation of the batch still happens at drain.
    pub fn pending_deadline(self, submitted: u64, returned: u64, ready: impl FnOnce() -> u64) -> Option<u64> {
        let index = self.force_through(submitted, returned)?;
        (!self.tracks_callbacks() || ready() <= index - returned).then_some(index)
    }

    pub fn check(self, submitted: u64, returned: u64) -> Result<(), String> {
        if returned > submitted || self.required(submitted).is_some_and(|index| returned <= index) {
            return Err(format!("VideoToolbox returned {returned} samples for {submitted} pictures at delay {}", self.delay()));
        }
        Ok(())
    }
}

pub fn ticks(index: u64, step: u32) -> Result<i64, String> {
    i64::try_from(index).ok().and_then(|i| i.checked_mul(i64::from(step))).ok_or_else(|| "frame index out of range".into())
}

/// Reordering is disabled. Validate the entire callback batch before
/// advancing the cursor or publishing any of it, including the flush tail.
pub fn validate_batch(
    mut outstanding: std::ops::Range<u64>,
    step: u32,
    packets: impl IntoIterator<Item = (i64, i64, bool)>,
    final_batch: bool,
) -> Result<u64, String> {
    for (pts, dts, key) in packets {
        let index = outstanding.next().ok_or("VideoToolbox returned an extra frame")?;
        let expected = ticks(index, step)?;
        if pts != expected || dts != expected {
            return Err(format!("VideoToolbox frame {index} expected time {expected}, got PTS {pts} DTS {dts}"));
        }
        if index == 0 && !key {
            return Err("VideoToolbox did not start with an IDR".into());
        }
    }
    if final_batch && !outstanding.is_empty() {
        return Err(format!("VideoToolbox returned {} samples for {} pictures after drain", outstanding.start, outstanding.end));
    }
    Ok(outstanding.start)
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
    fn batches_and_delayed_tails_must_partition_the_original_timeline() {
        let step = 1001;
        let packet = |i: u64| (i as i64 * 1001, i as i64 * 1001, i == 0);
        for count in 0..=12 {
            for split in 0..=count {
                let returned = validate_batch(0..count, step, (0..split).map(packet), false).unwrap();
                assert_eq!(returned, split);
                assert_eq!(validate_batch(returned..count, step, (split..count).map(packet), true).unwrap(), count);
                if split < count {
                    assert!(validate_batch(returned..count, step, (split + 1..count).map(packet), true).is_err());
                }
            }
        }
        assert!(validate_batch(0..1, step, [(0, 0, false)], false).is_err());
        assert!(validate_batch(2..4, step, [packet(2), packet(2)], true).is_err());
        assert!(validate_batch(2..4, step, [packet(3), packet(2)], true).is_err());
        assert!(validate_batch(2..4, step, [packet(2), packet(3), packet(4)], false).is_err());
        assert!(validate_batch(2..3, step, [(2002, 1001, false)], true).is_err());
        assert!(validate_batch(u64::MAX - 1..u64::MAX, step, [packet(1)], true).is_err());
    }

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
                || 0,
                |until| {
                    // The old policy always completed through the newest input.
                    let last = if prefix { until.unwrap_or(index - 1) } else { index - 1 };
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
    fn normal_exports_skip_satisfied_deadlines_without_requiring_a_pool() {
        let control = Queue::parse(Some("legacy")).unwrap();
        let normal = Queue::parse(None).unwrap();
        assert_eq!(normal.delay(), control.delay());
        assert!(normal.threshold().is_none());
        assert_eq!(normal.force_through(1, 0), Some(0));
        assert_eq!(normal.force_through(1, 1), None);
        assert!(normal.check(1, 0).is_err());
        let due = normal.delay() + 2;
        assert_eq!(normal.pending_deadline(due, 1, || 0), Some(1));
        assert_eq!(normal.pending_deadline(due, 1, || 1), None);
        assert_eq!(normal.pending_deadline(due, 2, || panic!("already returned")), None);
        assert_eq!(control.pending_deadline(due, 2, || panic!("legacy control")), Some(1));
        for latency in [0, 1, 4, 8, 12] {
            let (before, forced) = wall(control, 1, latency);
            let (after, fewer) = wall(normal, 1, latency);
            assert_eq!(before, after);
            assert!(fewer < forced);
        }
    }

    #[test]
    fn overlap_helps_only_when_delayed_work_is_exposed() {
        let control = Queue::parse(Some("legacy")).unwrap();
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
