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
    pub(super) fn packet_limit(&self) -> Option<u64> {
        self.peak.as_ref().map(|peak| u64::from(peak.limit))
    }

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
        // jobs::place rejects empty packets. Debit one byte per owed
        // picture, including pictures delayed until the flush batch.
        let minimum = bytes + u128::from(remaining);
        if minimum * 20 > reference * 21 {
            return Err("VT quality cannot fit the remaining pictures in the matched video byte budget");
        }
        if remaining == 0 && bytes * 20 < reference * 19 {
            return Err("VT quality finished below the matched video byte budget");
        }
        if let Some(peak) = &self.peak {
            let window = count.min(u64::from(peak.samples));
            let limit = u64::from(peak.limit);
            // The first IDR may use almost the entire peak. Its window
            // must still have room for the other pictures. Once full, each
            // new picture displaces at least one byte from the old window.
            if peak.bytes + window.saturating_sub(frames) > limit {
                return Err("VT quality cannot fit the first window under the one-second limit");
            }
            // After the one-byte floor, every group of up to 'window'
            // pictures has at most (limit - window) excess bytes. Even a
            // partial tail is contained in a full window ending at EOF.
            let groups = remaining.div_ceil(window);
            let possible = minimum + u128::from(groups) * u128::from(limit - window);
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
    fn only_an_enforced_scalar_peak_bounds_the_exchange_packet() {
        let mut point = scalar([3, 1], 2, 1000);
        let mut trial = Trial::new(&point);
        let limit = trial.packet_limit().unwrap();
        assert!(matches!(deliver(&mut trial, Some(0), 0, limit + 1), Err(Rejection::Budget(_))));
        point.max_kbps = None;
        assert!(Trial::new(&point).packet_limit().is_none());
        point.vt_quality_permille = None;
        point.bitrate_kbps = point.fallback_kbps;
        point.max_kbps = Some(point.bitrate_kbps);
        point.argument().unwrap();
        assert!(Trial::new(&point).packet_limit().is_none());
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
    fn first_key_and_peak_follow_delivery_after_an_empty_reply() {
        let run = |key, tail| {
            let mut trial = Trial::new(&scalar([3, 1], 2, 1000));
            trial.observe(&Verdict::Packets { job: 1, frame: Some(0), slot: Some(0), packets: vec![] }, "")?;
            let packets = vec![
                Packet { offset: 0, len: 900, pts: 0, dts: 0, key },
                Packet { offset: 900, len: tail, pts: 1, dts: 1, key: false },
            ];
            trial.observe(&Verdict::Packets { job: 1, frame: None, slot: None, packets }, "")
        };
        assert!(run(true, 100).is_ok());
        assert!(matches!(run(false, 100), Err(Rejection::Protocol(_))));
        assert!(matches!(run(true, 101), Err(Rejection::Budget(_))));
    }

    #[test]
    fn a_burst_must_leave_space_for_delayed_nonempty_pictures() {
        let rate = [3, 1];
        let p = scalar(rate, 4, 2103);
        p.argument().unwrap();
        // The last partial window shares two pictures with the first.
        // 1998 bytes are attainable. A reference of 2104 requires 1999.
        assert!(scalar(rate, 4, 2104).argument().is_err());
        let mut trial = Trial::new(&p);
        deliver(&mut trial, Some(0), 0, 998).unwrap();
        deliver(&mut trial, None, 1, 1).unwrap();
        deliver(&mut trial, None, 2, 1).unwrap();
        deliver(&mut trial, None, 3, 998).unwrap();
        assert!(matches!(deliver(&mut Trial::new(&p), Some(0), 0, 999), Err(Rejection::Budget(_))));
        let short = scalar(rate, 2, 1000);
        assert!(deliver(&mut Trial::new(&short), Some(0), 0, 999).is_ok());
    }

    #[test]
    fn uncapped_guard_counts_the_delayed_tail_before_the_receipt() {
        let mut p = scalar([30, 1], 2, 1000);
        p.max_kbps = None;
        let mut trial = Trial::new(&p);
        assert!(matches!(deliver(&mut trial, Some(0), 0, 1050), Err(Rejection::Budget(_))));
        for (idr, tail, fits) in [(1049, 1, true), (900, 50, true), (900, 49, false)] {
            let mut trial = Trial::new(&p);
            deliver(&mut trial, Some(0), 0, idr).unwrap();
            assert_eq!(deliver(&mut trial, None, 1, tail).is_ok(), fits);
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
