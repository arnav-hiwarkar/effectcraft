//! Operator-supplied calibration only. A helper or project cannot grant itself
//! an extra session. A missing or stale match keeps exclusive admission.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde::Deserialize;

use super::VideoError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    keys: [String; 2],
    // Per round: solo A, solo B, concurrent A, concurrent B, enclosing wall.
    seconds: [[f64; 5]; 5],
    physical_engines: [String; 2],
    quality: [Quality; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Quality {
    key: String,
    points: u32,
    worst_scene_bd_pct_yuv: [f64; 3],
    median_speed_vs_patched_sw: f64,
    independent_decode_and_metadata_passed: bool,
}

impl Quality {
    fn key(&self) -> Option<u64> {
        let hex = self.key.len() == 16 && self.key.bytes().all(|b| b.is_ascii_hexdigit());
        u64::from_str_radix(&self.key, 16).ok().filter(|_| hex)
    }

    fn qualifies(&self) -> bool {
        self.points >= 4
            && self.independent_decode_and_metadata_passed
            && self.median_speed_vs_patched_sw >= 1.5
            && self.worst_scene_bd_pct_yuv.iter().all(|&v| v > -100.0 && v <= 2.0)
    }
}

/// One curve and the tested ends it may be used between, both inclusive.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    kbps: [u32; 2],
    frames: [u64; 2],
    quality: Quality,
}

/// Trusted installation data. Never selects a program or supplies arguments.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledCalibration {
    pub api: String,
    pub generation: String,
    pub render_node: Option<u16>,
    ranges: Vec<Range>,
}

impl InstalledCalibration {
    pub fn qualified(&self) -> bool {
        let mut keys = HashSet::new();
        !self.generation.trim().is_empty()
            && self.render_node.is_none_or(|n| (100..=999).contains(&n))
            && (1..=256).contains(&self.ranges.len())
            && self.ranges.iter().all(|r| {
                (1..=r.kbps[1]).contains(&r.kbps[0])
                    && (1..=r.frames[1]).contains(&r.frames[0])
                    && r.quality.key().is_some_and(|key| keys.insert(key))
                    && r.quality.qualifies()
            })
    }

    pub fn accepts(&self, key: u64, kbps: u32, frames: u64) -> bool {
        let covers = |r: &Range| r.quality.key() == Some(key) && (r.kbps[0]..=r.kbps[1]).contains(&kbps) && (r.frames[0]..=r.frames[1]).contains(&frames);
        self.qualified() && self.ranges.iter().any(covers)
    }
}

/// Minimum median throughput relative to running the faster solo twice.
pub const MIN_PAIR_SPEEDUP: f64 = 1.2;

/// The two concurrent render calls must fit inside the measured wall
/// and overlap. Include startup in the denominator and never give the
/// pair credit for how slowly its weaker provider runs in isolation.
pub fn pair_speedup(seconds: [f64; 5]) -> Option<f64> {
    let [a, b, left, right, wall] = seconds;
    if seconds.iter().any(|&s| !s.is_finite() || s <= 0.0) || wall < left.max(right) || left + right <= wall {
        return None;
    }
    let ratio = (a.min(b) / wall) * 2.0;
    ratio.is_finite().then_some(ratio)
}

impl Profile {
    fn lane(&self, key: u64) -> Option<Lane> {
        let keys = [u64::from_str_radix(&self.keys[0], 16).ok()?, u64::from_str_radix(&self.keys[1], 16).ok()?];
        let index = keys.iter().position(|&k| k == key)?;
        let [a, b] = self.physical_engines.each_ref().map(|s| s.trim());
        if keys[0] == keys[1] || a.is_empty() || b.is_empty() || a.eq_ignore_ascii_case(b) {
            return None;
        }
        for (i, q) in self.quality.iter().enumerate() {
            if q.key != self.keys[i] || !q.qualifies() {
                return None;
            }
        }
        // At least three qualifying rounds put the median at or above
        // the floor. Even a losing round must demonstrate valid overlap.
        let mut wins = 0;
        for seconds in self.seconds {
            wins += usize::from(pair_speedup(seconds)? >= MIN_PAIR_SPEEDUP);
        }
        (wins >= 3).then_some(Lane { keys, bit: 1 << index })
    }
}

#[derive(Clone, Copy)]
struct Lane {
    keys: [u64; 2],
    bit: u8,
}

#[derive(Default)]
struct Pool {
    keys: Option<[u64; 2]>,
    busy: u8,
}

impl Pool {
    fn claim(&mut self, lane: Option<Lane>) -> Result<u8, VideoError> {
        let keys = lane.map(|l| l.keys);
        let mask = lane.map_or(3, |l| l.bit);
        if self.busy != 0 && (keys != self.keys || self.busy & mask != 0) {
            return Err(VideoError::EngineBusy);
        }
        self.keys = keys;
        self.busy |= mask;
        Ok(mask)
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool { keys: None, busy: 0 });

pub(super) struct BridgePermit(u8);

impl BridgePermit {
    pub(super) fn acquire(key: Option<u64>) -> Result<Arc<Self>, VideoError> {
        let lane = key.and_then(|key| {
            let raw = std::env::var("EFFECTCRAFT_HW_PAIR_V1").ok()?;
            serde_json::from_str::<Profile>(&raw).ok()?.lane(key)
        });
        let mask = POOL.lock().map_err(|_| VideoError::EngineBusy)?.claim(lane)?;
        Ok(Arc::new(Self(mask)))
    }
}

impl Drop for BridgePermit {
    fn drop(&mut self) {
        if let Ok(mut pool) = POOL.lock() {
            pool.busy &= !self.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            keys: ["a".into(), "b".into()],
            seconds: [[2.0, 2.5, 2.6, 2.7, 3.0]; 5],
            physical_engines: ["gpu0".into(), "gpu1".into()],
            quality: ["a", "b"].map(|key| Quality {
                key: key.into(),
                points: 4,
                worst_scene_bd_pct_yuv: [0.0, -0.5, 2.0],
                median_speed_vs_patched_sw: 1.5,
                independent_decode_and_metadata_passed: true,
            }),
        }
    }

    #[test]
    fn automatic_admission_never_leaves_the_measured_range() {
        let [mut quality, _] = profile().quality;
        quality.key = "000000000000000a".into();
        let range = Range { kbps: [4000, 16000], frames: [60, 900], quality };
        let mut table = InstalledCalibration { api: "qsv".into(), generation: "test".into(), render_node: None, ranges: vec![range] };
        for (kbps, frames) in [(4000, 60), (11_987, 181), (16000, 900)] {
            assert!(table.accepts(10, kbps, frames));
            assert!(!table.accepts(11, kbps, frames));
        }
        for (kbps, frames) in [(3999, 181), (16001, 181), (0, 181), (11_987, 59), (11_987, 901)] {
            assert!(!table.accepts(10, kbps, frames), "{kbps} kbps, {frames} frames");
        }
        table.ranges[0].quality.points = 3;
        assert!(!table.accepts(10, 8000, 180));
        table.ranges[0].quality.points = 4;
        table.ranges[0].quality.independent_decode_and_metadata_passed = false;
        assert!(!table.accepts(10, 8000, 180));
        table.ranges[0].quality.independent_decode_and_metadata_passed = true;
        table.ranges[0].kbps.reverse();
        assert!(!table.accepts(10, 8000, 180));
    }

    #[test]
    fn only_the_measured_peer_can_overlap() {
        let p = profile();
        let mut pool = Pool::default();
        let first = pool.claim(p.lane(10)).unwrap();
        assert!(pool.claim(p.lane(10)).is_err());
        assert!(pool.claim(p.lane(12)).is_err());
        let second = pool.claim(p.lane(11)).unwrap();
        pool.busy &= !first;
        assert!(pool.claim(None).is_err());
        pool.busy &= !second;
        assert!(pool.claim(None).is_ok());
        assert!(pool.claim(p.lane(11)).is_err());
    }

    #[test]
    fn marginal_gains_and_two_outliers_cannot_enable_fanout() {
        let mut p = profile();
        // Three 1.1x rounds and two strong wins. The old >1 gate admitted this.
        p.seconds[..3].fill([5.5, 8.0, 8.0, 9.0, 10.0]);
        assert!(p.lane(10).is_none());
        // Exactly 1.2x is sufficient, irrespective of provider order.
        p.seconds[2] = [8.0, 6.0, 9.0, 8.0, 10.0];
        assert!(p.lane(10).is_some());
        // A fabricated short wall or a non-overlapping losing round
        // invalidates the entire measurement, even with three good wins.
        p.seconds[0] = [5.5, 8.0, 8.0, 9.0, 8.5];
        assert!(p.lane(10).is_none());
        p.seconds[0] = [5.5, 8.0, 8.0, 9.0, 17.0];
        assert!(p.lane(10).is_none());
    }

    #[test]
    fn no_extra_session_for_alias_chroma_loss_or_slow_median() {
        let mut p = profile();
        p.physical_engines[1] = " GPU0 ".into();
        assert!(p.lane(10).is_none());
        let mut p = profile();
        p.quality[1].worst_scene_bd_pct_yuv[2] = 2.01;
        assert!(p.lane(10).is_none());
        let mut p = profile();
        p.seconds[..2].fill([2.0, 9.0, 3.0, 9.0, 9.5]);
        assert!(p.lane(10).is_some());
        p.seconds[2] = p.seconds[0];
        assert!(p.lane(10).is_none());
    }
}
