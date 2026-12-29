//! Operator-supplied calibration only. A helper or project cannot grant itself
//! an extra session. A missing or stale match keeps exclusive admission.
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;

use super::VideoError;

// Bound speculative launches before hello identifies the device. Leave room
// for a measured pair. Only BridgePermit can admit concurrent bridge jobs.
static FREE_SESSIONS: AtomicUsize = AtomicUsize::new(2);

pub(super) struct SessionSlot(());

impl SessionSlot {
    pub(super) fn acquire() -> Result<Self, VideoError> {
        FREE_SESSIONS.try_update(Ordering::Relaxed, Ordering::Relaxed, |free| free.checked_sub(1)).map(|_| Self(())).map_err(|_| VideoError::EngineBusy)
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        FREE_SESSIONS.fetch_add(1, Ordering::Relaxed);
    }
}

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
    workload: Option<CalibrationWorkload>,
    points: u32,
    worst_scene_bd_pct_yuv: [f64; 3],
    worst_scene_bd_pct_vmaf: f64,
    median_speed_vs_patched_sw: f64,
    independent_decode_and_metadata_passed: bool,
}

/// Cheap rejection before helper startup. This subset of the live probe
/// key is never sufficient for admitting a session.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CalibrationWorkload {
    pub codec: super::Codec,
    pub bit_depth: u8,
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    pub kbps: u32,
}

impl Quality {
    fn qualifies(&self) -> bool {
        self.points >= 4
            && self.independent_decode_and_metadata_passed
            && self.median_speed_vs_patched_sw >= 1.5
            && self.worst_scene_bd_pct_yuv.into_iter().chain([self.worst_scene_bd_pct_vmaf]).all(|v| v > -100.0 && v <= 2.0)
    }
}

/// Trusted installation data. Never selects a program or supplies arguments.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledCalibration {
    pub api: String,
    pub generation: String,
    pub render_node: Option<u16>,
    quality: Vec<Quality>,
}

impl InstalledCalibration {
    pub fn qualified(&self) -> bool {
        let mut keys = HashSet::new();
        !self.generation.trim().is_empty()
            && self.render_node.is_none_or(|n| (100..=999).contains(&n))
            && (1..=256).contains(&self.quality.len())
            && self.quality.iter().all(|q| {
                q.key.len() == 16
                    && q.key.bytes().all(|b| b.is_ascii_hexdigit())
                    && u64::from_str_radix(&q.key, 16).is_ok_and(|key| keys.insert(key))
                    && q.qualifies()
            })
    }

    /// Apply after validating the complete installation table. Filter once so
    /// the preflight score and the live key check see the same evidence.
    pub fn require_workload(&mut self) {
        let before = self.quality.len();
        self.quality.retain(|q| q.workload.is_some());
        let removed = before - self.quality.len();
        if removed != 0 {
            log::info!("automatic hardware: excluded {removed} {} calibration rows without workload metadata", self.api);
        }
    }

    /// A missing row rules out this movie only when all rows have workload
    /// metadata. Legacy tables retain their live probe at lower priority.
    /// Use the slowest matching score when cadence or GOP are ambiguous.
    pub fn probe_priority(&self, movie: CalibrationWorkload) -> Option<f64> {
        self.quality
            .iter()
            .filter(|q| q.workload == Some(movie))
            .map(|q| q.median_speed_vs_patched_sw)
            .reduce(f64::min)
            .or_else(|| self.quality.iter().any(|q| q.workload.is_none()).then_some(0.0))
    }

    fn point(&self, key: u64) -> Option<&Quality> {
        if !self.qualified() {
            return None;
        }
        // qualified() checks uniqueness across numeric key aliases.
        self.quality.iter().find(|q| u64::from_str_radix(&q.key, 16) == Ok(key))
    }

    pub fn accepts(&self, key: u64) -> bool {
        self.point(key).is_some()
    }

    pub(super) fn accepts_movie(&self, key: u64, movie: CalibrationWorkload) -> bool {
        self.point(key).is_some_and(|q| q.workload.is_none_or(|workload| workload == movie))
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

// Settings keys change with bitrate, frame count and helper installation.
// Without device evidence, reserve the whole API across those variations.
#[derive(Clone, PartialEq, Eq)]
enum Endpoint {
    Drm(u64),
    Api(String),
}

impl Endpoint {
    fn new(api: &str, physical: Option<u64>) -> Self {
        physical.map_or_else(|| Self::Api(api.trim().to_ascii_lowercase()), Self::Drm)
    }
}

#[derive(Default)]
struct Pool {
    keys: Option<[u64; 2]>,
    busy: u8,
    endpoints: [Option<Endpoint>; 2],
}

impl Pool {
    fn claim(&mut self, lane: Option<Lane>, endpoint: Endpoint) -> Result<u8, VideoError> {
        let keys = lane.map(|l| l.keys);
        let mask = lane.map_or(3, |l| l.bit);
        if self.busy != 0 && (keys != self.keys || self.busy & mask != 0) {
            return Err(VideoError::EngineBusy);
        }
        // Independent provider keys and different operator labels cannot
        // override local evidence that both APIs address one DRM device.
        if self.endpoints.iter().flatten().any(|held| held == &endpoint) {
            return Err(VideoError::EngineBusy);
        }
        self.keys = keys;
        self.busy |= mask;
        self.set_device(mask, Some(endpoint));
        Ok(mask)
    }

    fn release(&mut self, mask: u8) {
        self.busy &= !mask;
        self.set_device(mask, None);
    }

    fn set_device(&mut self, mask: u8, endpoint: Option<Endpoint>) {
        for (index, slot) in self.endpoints.iter_mut().enumerate() {
            if mask & (1 << index) != 0 {
                slot.clone_from(&endpoint);
            }
        }
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool { keys: None, busy: 0, endpoints: [None, None] });

pub(super) struct BridgePermit(u8);

impl BridgePermit {
    pub(super) fn acquire(key: Option<u64>, api: &str, physical: Option<u64>) -> Result<Arc<Self>, VideoError> {
        let lane = key.and_then(|key| {
            let raw = std::env::var("EFFECTCRAFT_HW_PAIR_V1").ok()?;
            serde_json::from_str::<Profile>(&raw).ok()?.lane(key)
        });
        let mask = POOL.lock().map_err(|_| VideoError::EngineBusy)?.claim(lane, Endpoint::new(api, physical))?;
        Ok(Arc::new(Self(mask)))
    }
}

impl Drop for BridgePermit {
    fn drop(&mut self) {
        if let Ok(mut pool) = POOL.lock() {
            pool.release(self.0);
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
                workload: None,
                points: 4,
                worst_scene_bd_pct_yuv: [0.0, -0.5, 2.0],
                worst_scene_bd_pct_vmaf: 1.0,
                median_speed_vs_patched_sw: 1.5,
                independent_decode_and_metadata_passed: true,
            }),
        }
    }

    #[test]
    fn automatic_admission_requires_one_exact_qualified_point() {
        let [mut q, _] = profile().quality;
        q.key = "000000000000000a".into();
        let mut table = InstalledCalibration { api: "qsv".into(), generation: "test".into(), render_node: None, quality: vec![q] };
        assert!(table.accepts(10));
        assert!(!table.accepts(11));
        table.quality[0].points = 3;
        assert!(!table.accepts(10));
        table.quality[0].points = 4;
        table.quality[0].independent_decode_and_metadata_passed = false;
        assert!(!table.accepts(10));
    }

    #[test]
    fn preflight_and_live_key_must_agree_on_the_same_row() {
        let movie = CalibrationWorkload { codec: super::super::Codec::Hevc, bit_depth: 8, width: 1920, height: 1080, frames: 120, kbps: 8000 };
        let other = CalibrationWorkload { frames: 121, ..movie };
        let [mut a, mut b] = profile().quality;
        a.key = "000000000000000a".into();
        b.key = "000000000000000b".into();
        a.workload = Some(movie);
        b.workload = Some(other);
        let mut table = InstalledCalibration { api: "qsv".into(), generation: "test".into(), render_node: None, quality: vec![a, b] };
        assert!(table.probe_priority(movie).is_some());
        assert!(table.accepts_movie(10, movie));
        assert!(!table.accepts_movie(11, movie));
        assert!(table.accepts_movie(11, other));
        assert!(table.probe_priority(CalibrationWorkload { bit_depth: 10, ..movie }).is_none());
        table.quality[1].workload = None;
        assert!(table.accepts_movie(11, other));
        assert!(!table.accepts_movie(10, other));

        // A matching workload must not lend its priority to a legacy live key.
        assert!(table.probe_priority(other).is_some());
        table.require_workload();
        assert!(table.probe_priority(other).is_none());
        assert!(table.probe_priority(movie).is_some());
        assert!(table.accepts_movie(10, movie));
        assert!(!table.accepts_movie(11, movie));
    }

    #[test]
    fn only_the_measured_peer_can_overlap() {
        let p = profile();
        let mut pool = Pool::default();
        let first = pool.claim(p.lane(10), Endpoint::new("nvenc", None)).unwrap();
        assert!(pool.claim(p.lane(10), Endpoint::new("nvenc", None)).is_err());
        assert!(pool.claim(p.lane(12), Endpoint::new("amf", None)).is_err());
        assert!(matches!(pool.claim(p.lane(11), Endpoint::new("NVENC", None)), Err(VideoError::EngineBusy)));
        let second = pool.claim(p.lane(11), Endpoint::new("qsv", None)).unwrap();
        pool.release(first);
        assert!(pool.claim(None, Endpoint::new("amf", None)).is_err());
        pool.release(second);
        assert!(pool.claim(None, Endpoint::new("amf", None)).is_ok());
        assert!(pool.claim(p.lane(11), Endpoint::new("qsv", None)).is_err());
    }

    #[test]
    fn two_qualified_apis_cannot_share_the_same_render_device() {
        let p = profile();
        for (a, b) in [(10, 11), (11, 10)] {
            let mut pool = Pool::default();
            let first = pool.claim(p.lane(a), Endpoint::Drm(42)).unwrap();
            assert!(matches!(pool.claim(p.lane(b), Endpoint::Drm(42)), Err(VideoError::EngineBusy)));
            let second = pool.claim(p.lane(b), Endpoint::Drm(53)).unwrap();
            pool.release(first);
            assert!(pool.claim(p.lane(a), Endpoint::Drm(53)).is_err());
            let replacement = pool.claim(p.lane(a), Endpoint::Drm(42)).unwrap();
            pool.release(second);
            pool.release(replacement);
            let exclusive = pool.claim(None, Endpoint::Drm(53)).unwrap();
            pool.release(exclusive);
            assert!(pool.claim(p.lane(a), Endpoint::Drm(53)).is_ok());
        }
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
        p.quality[0].worst_scene_bd_pct_vmaf = 2.01;
        assert!(p.lane(11).is_none());
        let mut p = profile();
        p.seconds[..2].fill([2.0, 9.0, 3.0, 9.0, 9.5]);
        assert!(p.lane(10).is_some());
        p.seconds[2] = p.seconds[0];
        assert!(p.lane(10).is_none());
    }
}
