//! Exact scalar trials only. Reject an impossible result as soon as the
//! copied video samples prove it. Never extrapolate from their average size.
use std::collections::VecDeque;

use super::Point;

pub(super) struct Budget {
    reference: Option<(u64, u64)>,
    peak: Option<Peak>,
}

struct Peak {
    samples: u32,
    limit: u32,
    sizes: VecDeque<u32>,
    bytes: u64,
}

impl Budget {
    // Point checks the rational timebase and peak units before construction.
    pub(super) fn new(point: &Point) -> Self {
        let [num, den] = point.rate;
        // At fixed cadence with no reorder, each half-open decode second
        // contains at most ceil(num / den) whole sample starts.
        let peak = point.max_kbps.map(|kbps| Peak { samples: num.div_ceil(den), limit: kbps * 125, sizes: VecDeque::new(), bytes: 0 });
        Self { reference: point.frames.zip(point.match_video_bytes), peak }
    }

    pub(super) fn validate(&self) -> Result<(), &'static str> {
        // Bound the rolling history to 256 KiB of sample lengths, even if
        // a caller supplies a timebase far outside normal video rates.
        if self.peak.as_ref().is_some_and(|peak| peak.samples > 65_536) {
            return Err("VT quality peak needs more than 65536 samples of history");
        }
        self.reachable(0, 0)
    }

    pub(super) fn observe(&mut self, len: u64, frames: u64, bytes: u64) -> Result<(), &'static str> {
        if let Some(peak) = &mut self.peak {
            if peak.sizes.len() == peak.samples as usize
                && let Some(old) = peak.sizes.pop_front()
            {
                peak.bytes -= u64::from(old);
            }
            if len > u64::from(peak.limit) - peak.bytes {
                return Err("VT quality exceeded the one-second video byte limit");
            }
            peak.bytes += len;
            peak.sizes.push_back(len as u32);
        }
        self.reachable(frames, bytes)
    }

    fn reachable(&self, frames: u64, bytes: u64) -> Result<(), &'static str> {
        let Some((count, reference)) = self.reference else { return Ok(()) };
        let remaining = count.checked_sub(frames).ok_or("VT quality delivered extra pictures")?;
        let reference = u128::from(reference);
        let bytes = u128::from(bytes);
        if bytes * 20 > reference * 21 {
            return Err("VT quality has already exceeded the matched video byte budget");
        }
        if let Some(peak) = &self.peak {
            // Partition the remaining samples into disjoint groups. Each
            // group fits inside one second. Even the partial last group
            // gets a full peak, so this is an upper bound, not a forecast.
            let groups = remaining.div_ceil(u64::from(peak.samples));
            let possible = bytes + u128::from(groups) * u128::from(peak.limit);
            if possible * 20 < reference * 19 {
                return Err("VT quality cannot reach the matched video byte budget under the one-second limit");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Point, Rejection, Trial, Verdict};
    use crate::video::jobs::Packet;
    use serde_json::json;

    fn scalar(rate: [u32; 2], frames: u64, reference: u64) -> Point {
        serde_json::from_value(json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":rate, "keyint":60, "fallback_kbps":15000, "bitrate_kbps":0, "vt_quality_permille":825,
            "max_kbps":8, "frames":frames, "match_video_bytes":reference
        }))
        .unwrap()
    }

    fn deliver(trial: &mut Trial, index: Option<u64>, dts: i64, len: u64) -> Result<(), Rejection> {
        let packets = vec![Packet { offset: 0, len, pts: dts, dts, key: dts == 0 }];
        trial.observe(&Verdict::Packets { job: 1, frame: index, slot: index.map(|_| 0), packets }, "")
    }

    #[test]
    fn peak_follows_decode_time_across_batches_and_the_delayed_tail() {
        // Both clocks fit three sample starts per half-open second. On
        // the integer clock the oldest packet expires exactly at 1 s.
        for rate in [[3, 1], [5, 2]] {
            let run = |tail| {
                let mut trial = Trial::new(&scalar(rate, 4, 1010));
                let step = i64::from(rate[1]);
                deliver(&mut trial, Some(0), 0, 10)?;
                deliver(&mut trial, Some(1), step, 500)?;
                deliver(&mut trial, Some(2), step * 2, 490)?;
                deliver(&mut trial, None, step * 3, tail)
            };
            assert!(run(10).is_ok());
            // Still inside the total guard. Only the shifted second fails.
            assert!(matches!(run(11), Err(Rejection::Budget(_))));
        }
    }

    #[test]
    fn only_impossible_prefixes_are_rejected_before_drain() {
        let rate = [30000, 1001];
        // A full window has 30 pictures and permits at most 1000 bytes.
        assert!(scalar(rate, 30, 2000).argument().is_err());
        let p = scalar(rate, 31, 2000);
        p.argument().unwrap();
        // With 30 pictures remaining, the most we can reach is 900 + 1000.
        assert!(deliver(&mut Trial::new(&p), Some(0), 0, 900).is_ok());
        assert!(matches!(deliver(&mut Trial::new(&p), Some(0), 0, 899), Err(Rejection::Budget(_))));
        assert!(matches!(deliver(&mut Trial::new(&p), Some(0), 1, 900), Err(Rejection::Protocol(_))));
        let mut uncapped = scalar(rate, 1000, 1000);
        uncapped.max_kbps = None;
        assert!(deliver(&mut Trial::new(&uncapped), Some(0), 0, 1).is_ok());
        assert!(matches!(deliver(&mut Trial::new(&uncapped), Some(0), 0, 1051), Err(Rejection::Budget(_))));
    }
}
