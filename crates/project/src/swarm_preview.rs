//! Opt-in preview/memory/GPU-ROI/camera-once experiments (`factory/swarm-preview`).
//!
//! Reimplemented from the ideas in upstream storytold/effectcraft #5764
//! (reorder keeps preview cache), #5150 (release stale preview series),
//! #4135 (GPU ROI economics) and #4180 (camera worked out once per frame),
//! read-only; no upstream code is copied. Everything here is **off by
//! default**: nothing changes unless `EFFECTCRAFT_SWARM_PREVIEW=1`.
//!
//! Counters and receipts are customizable so a Mac/AnayPC run can report
//! exactly what fired, in the shape the harness wants:
//!
//! - `EFFECTCRAFT_SWARM_PREVIEW=1` enables all four slices.
//! - `EFFECTCRAFT_SWARM_PREVIEW_STALE_GRACE_MS` (default 3000): a preview
//!   series nobody shows/requests/renders leaves RAM after this long.
//! - `EFFECTCRAFT_SWARM_PREVIEW_SCAN_MS` (default 1000): stale-scan throttle.
//! - `EFFECTCRAFT_SWARM_PREVIEW_STALE_MAX_PER_SCAN` (default 64, 0 =
//!   unlimited): bounded-credit stale release (Neon pipeline: bounded
//!   queues, never block the foreground/offline path) — excess stale
//!   series defer to the next scan instead of stalling a viewer pass.
//! - `EFFECTCRAFT_SWARM_PREVIEW_ROI_MIN_SAVING_PERMILLE` (default 0): GPU
//!   ROI is declined (CPU fallback) when it saves less than this share of
//!   the full frame, in permille (0..=1000).
//! - `EFFECTCRAFT_SWARM_PREVIEW_CAMERA_MEMO_ENTRIES` (default 8): bounded
//!   per-thread active-camera memo size; 0 disables the memo only.
//! - `EFFECTCRAFT_SWARM_PREVIEW_RECEIPT=off|kv|json` (default `off`):
//!   receipt rendering for [`Counters::receipt`].
//! - `EFFECTCRAFT_SWARM_PREVIEW_RECEIPT_FIELDS=a,b,c` (default: all):
//!   which counter fields a receipt carries, in the given order. Unknown
//!   names are ignored, so harnesses can ask for a stable subset.
//!
//! Kill criterion for every slice: any frame that differs from the
//! flag-off render, or a receipt showing the slice firing where its
//! guard said it must not. No speed or memory claim is made here; the
//! counters exist so the claim can be measured on real hardware.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

/// Receipt rendering chosen by the operator/harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReceiptFormat {
    #[default]
    Off,
    Kv,
    Json,
}

/// Operator-customizable knobs. Defaults are the upstream PRs' values
/// (3 s stale grace) or neutral (no ROI threshold, memo on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwarmPreviewConfig {
    pub enabled: bool,
    pub stale_grace_ms: u64,
    pub scan_ms: u64,
    pub stale_max_per_scan: usize,
    pub roi_min_saving_permille: u32,
    pub camera_memo_entries: usize,
    pub receipt: ReceiptFormat,
    /// Counter field names to include in receipts, in order; empty = all.
    pub receipt_fields: Vec<&'static str>,
}

impl Default for SwarmPreviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            stale_grace_ms: 3_000,
            scan_ms: 1_000,
            stale_max_per_scan: 64,
            roi_min_saving_permille: 0,
            camera_memo_entries: 8,
            receipt: ReceiptFormat::Off,
            receipt_fields: Vec::new(),
        }
    }
}

impl SwarmPreviewConfig {
    /// Parse from an environment lookup (injectable for tests). Invalid
    /// values fall back to the default for that knob, never to "on".
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut cfg = Self::default();
        cfg.enabled = get("EFFECTCRAFT_SWARM_PREVIEW").is_some_and(|v| v == "1");
        let num = |name: &str| get(name).and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(v) = num("EFFECTCRAFT_SWARM_PREVIEW_STALE_GRACE_MS") {
            cfg.stale_grace_ms = v;
        }
        if let Some(v) = num("EFFECTCRAFT_SWARM_PREVIEW_SCAN_MS") {
            cfg.scan_ms = v.max(1);
        }
        if let Some(v) = num("EFFECTCRAFT_SWARM_PREVIEW_STALE_MAX_PER_SCAN") {
            cfg.stale_max_per_scan = usize::try_from(v).unwrap_or(usize::MAX);
        }
        if let Some(v) = num("EFFECTCRAFT_SWARM_PREVIEW_ROI_MIN_SAVING_PERMILLE") {
            cfg.roi_min_saving_permille = u32::try_from(v).unwrap_or(1000).min(1000);
        }
        if let Some(v) = num("EFFECTCRAFT_SWARM_PREVIEW_CAMERA_MEMO_ENTRIES") {
            cfg.camera_memo_entries = usize::try_from(v).unwrap_or(usize::MAX).min(1024);
        }
        cfg.receipt = match get("EFFECTCRAFT_SWARM_PREVIEW_RECEIPT").as_deref() {
            Some("kv") => ReceiptFormat::Kv,
            Some("json") => ReceiptFormat::Json,
            _ => ReceiptFormat::Off,
        };
        if let Some(fields) = get("EFFECTCRAFT_SWARM_PREVIEW_RECEIPT_FIELDS") {
            cfg.receipt_fields = fields.split(',').map(str::trim).filter_map(|name| COUNTER_FIELDS.iter().copied().find(|f| *f == name)).collect();
        }
        cfg
    }

    /// The process config, read once from the environment.
    pub fn from_env() -> &'static Self {
        static CFG: std::sync::OnceLock<SwarmPreviewConfig> = std::sync::OnceLock::new();
        CFG.get_or_init(|| Self::from_lookup(|name| std::env::var(name).ok()))
    }
}

/// Every counter field, in receipt order. Names are stable: harnesses may
/// pin `..._RECEIPT_FIELDS` to a subset.
pub const COUNTER_FIELDS: &[&str] = &[
    "reorder_kept_windows",
    "reorder_dirty_windows",
    "reorder_full_invalidations_avoided",
    "stale_series_released",
    "stale_series_kept",
    "stale_bytes_released",
    "stale_series_deferred",
    "roi_accepted",
    "roi_declined",
    "roi_pixels_saved",
    "camera_memo_hits",
    "camera_memo_misses",
    "camera_memo_evictions",
];

/// What the four slices did. Plain data: callers accumulate locally and
/// merge into the process counters, or render a receipt directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub reorder_kept_windows: u64,
    pub reorder_dirty_windows: u64,
    pub reorder_full_invalidations_avoided: u64,
    pub stale_series_released: u64,
    pub stale_series_kept: u64,
    pub stale_bytes_released: u64,
    pub stale_series_deferred: u64,
    pub roi_accepted: u64,
    pub roi_declined: u64,
    pub roi_pixels_saved: u64,
    pub camera_memo_hits: u64,
    pub camera_memo_misses: u64,
    pub camera_memo_evictions: u64,
}

impl Counters {
    fn field(&self, name: &str) -> Option<u64> {
        Some(match name {
            "reorder_kept_windows" => self.reorder_kept_windows,
            "reorder_dirty_windows" => self.reorder_dirty_windows,
            "reorder_full_invalidations_avoided" => self.reorder_full_invalidations_avoided,
            "stale_series_released" => self.stale_series_released,
            "stale_series_kept" => self.stale_series_kept,
            "stale_bytes_released" => self.stale_bytes_released,
            "stale_series_deferred" => self.stale_series_deferred,
            "roi_accepted" => self.roi_accepted,
            "roi_declined" => self.roi_declined,
            "roi_pixels_saved" => self.roi_pixels_saved,
            "camera_memo_hits" => self.camera_memo_hits,
            "camera_memo_misses" => self.camera_memo_misses,
            "camera_memo_evictions" => self.camera_memo_evictions,
            _ => return None,
        })
    }

    pub fn merge(&mut self, other: &Counters) {
        for name in COUNTER_FIELDS {
            let (Some(a), Some(b)) = (self.field(name), other.field(name)) else { continue };
            let sum = a.saturating_add(b);
            match *name {
                "reorder_kept_windows" => self.reorder_kept_windows = sum,
                "reorder_dirty_windows" => self.reorder_dirty_windows = sum,
                "reorder_full_invalidations_avoided" => self.reorder_full_invalidations_avoided = sum,
                "stale_series_released" => self.stale_series_released = sum,
                "stale_series_kept" => self.stale_series_kept = sum,
                "stale_bytes_released" => self.stale_bytes_released = sum,
                "stale_series_deferred" => self.stale_series_deferred = sum,
                "roi_accepted" => self.roi_accepted = sum,
                "roi_declined" => self.roi_declined = sum,
                "roi_pixels_saved" => self.roi_pixels_saved = sum,
                "camera_memo_hits" => self.camera_memo_hits = sum,
                "camera_memo_misses" => self.camera_memo_misses = sum,
                "camera_memo_evictions" => self.camera_memo_evictions = sum,
                _ => {}
            }
        }
    }

    /// Render a receipt in the configured format/field subset.
    /// `None` when receipts are off.
    pub fn receipt(&self, cfg: &SwarmPreviewConfig) -> Option<String> {
        let fields: &[&str] = if cfg.receipt_fields.is_empty() { COUNTER_FIELDS } else { &cfg.receipt_fields };
        match cfg.receipt {
            ReceiptFormat::Off => None,
            ReceiptFormat::Kv => Some(fields.iter().filter_map(|name| self.field(name).map(|v| format!("{name}={v}"))).collect::<Vec<_>>().join(" ")),
            ReceiptFormat::Json => {
                Some(format!("{{{}}}", fields.iter().filter_map(|name| self.field(name).map(|v| format!("\"{name}\":{v}"))).collect::<Vec<_>>().join(",")))
            }
        }
    }
}

static PROCESS: [AtomicU64; COUNTER_FIELDS.len()] = [const { AtomicU64::new(0) }; COUNTER_FIELDS.len()];

fn bump(name: &str, by: u64) {
    if by == 0 {
        return;
    }
    if let Some(i) = COUNTER_FIELDS.iter().position(|f| *f == name)
        && let Some(slot) = PROCESS.get(i)
    {
        slot.fetch_add(by, Ordering::Relaxed);
    }
}

/// Merge local counters into the process totals (no-op when disabled, so
/// flag-off runs pay nothing and report nothing).
pub fn record(cfg: &SwarmPreviewConfig, local: &Counters) {
    if !cfg.enabled {
        return;
    }
    for name in COUNTER_FIELDS {
        if let Some(v) = local.field(name) {
            bump(name, v);
        }
    }
}

/// Process totals so far, for a receipt at a checkpoint the caller picks.
pub fn snapshot() -> Counters {
    let mut out = Counters::default();
    for (i, name) in COUNTER_FIELDS.iter().enumerate() {
        let v = PROCESS.get(i).map_or(0, |s| s.load(Ordering::Relaxed));
        let mut one = Counters::default();
        match *name {
            "reorder_kept_windows" => one.reorder_kept_windows = v,
            "reorder_dirty_windows" => one.reorder_dirty_windows = v,
            "reorder_full_invalidations_avoided" => one.reorder_full_invalidations_avoided = v,
            "stale_series_released" => one.stale_series_released = v,
            "stale_series_kept" => one.stale_series_kept = v,
            "stale_bytes_released" => one.stale_bytes_released = v,
            "stale_series_deferred" => one.stale_series_deferred = v,
            "roi_accepted" => one.roi_accepted = v,
            "roi_declined" => one.roi_declined = v,
            "roi_pixels_saved" => one.roi_pixels_saved = v,
            "camera_memo_hits" => one.camera_memo_hits = v,
            "camera_memo_misses" => one.camera_memo_misses = v,
            "camera_memo_evictions" => one.camera_memo_evictions = v,
            _ => {}
        }
        out.merge(&one);
    }
    out
}

/// #5150 decision: may a preview series leave RAM? Only when nothing
/// shows, requests, queues or renders it, and its newest frame has been
/// untouched for the whole grace period. Disk copies are untouched, so a
/// released series comes back from disk or renders again.
pub fn stale_series_release(newest_used_us: u64, now_us: u64, shown_or_requested: bool, queued_or_rendering: bool, cfg: &SwarmPreviewConfig) -> bool {
    cfg.enabled && !shown_or_requested && !queued_or_rendering && now_us.saturating_sub(newest_used_us) >= cfg.stale_grace_ms.saturating_mul(1_000)
}

/// #4135 decision: is a GPU ROI worth it? `saved_permille` is the share
/// of the full frame the ROI does not draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoiDecision {
    Accept { saved_pixels: u64, saved_permille: u32 },
    Decline { saved_permille: u32 },
}

pub fn roi_decision(full_pixels: u64, roi_pixels: u64, cfg: &SwarmPreviewConfig) -> RoiDecision {
    let saved_pixels = full_pixels.saturating_sub(roi_pixels);
    let saved_permille = if full_pixels == 0 { 0 } else { u32::try_from(saved_pixels.saturating_mul(1_000) / full_pixels).unwrap_or(1000) };
    if cfg.enabled && roi_pixels > 0 && roi_pixels < full_pixels && saved_permille >= cfg.roi_min_saving_permille {
        RoiDecision::Accept { saved_pixels, saved_permille }
    } else {
        RoiDecision::Decline { saved_permille }
    }
}

/// #4180 decision, as a bounded memo: the active camera for one immutable
/// snapshot at one time is worked out once, however many layers,
/// sub-samples and overlays ask. Callers key it on snapshot identity
/// (project/comp/camera-layer addresses + time + host identity), so an
/// edit that replaces any of those misses. Bounded LRU; capacity is
/// customizable and 0 disables the memo.
pub struct CameraMemo<K, V> {
    capacity: usize,
    entries: VecDeque<(K, V)>,
    pub counters: Counters,
}

impl<K: PartialEq, V: Copy> CameraMemo<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self { capacity, entries: VecDeque::new(), counters: Counters::default() }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn get_or_compute(&mut self, key: K, compute: impl FnOnce() -> V) -> V {
        if self.capacity == 0 {
            self.counters.camera_memo_misses = self.counters.camera_memo_misses.saturating_add(1);
            return compute();
        }
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == key) {
            self.counters.camera_memo_hits = self.counters.camera_memo_hits.saturating_add(1);
            if let Some(entry) = self.entries.remove(i) {
                let value = entry.1;
                self.entries.push_back(entry);
                return value;
            }
        }
        self.counters.camera_memo_misses = self.counters.camera_memo_misses.saturating_add(1);
        let value = compute();
        self.entries.push_back((key, value));
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
            self.counters.camera_memo_evictions = self.counters.camera_memo_evictions.saturating_add(1);
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with(pairs: &[(&str, &str)]) -> SwarmPreviewConfig {
        SwarmPreviewConfig::from_lookup(|name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_string()))
    }

    #[test]
    fn off_by_default_and_invalid_values_never_turn_it_on() {
        assert!(!SwarmPreviewConfig::default().enabled);
        assert!(!cfg_with(&[("EFFECTCRAFT_SWARM_PREVIEW", "yes")]).enabled);
        let cfg = cfg_with(&[
            ("EFFECTCRAFT_SWARM_PREVIEW", "1"),
            ("EFFECTCRAFT_SWARM_PREVIEW_STALE_GRACE_MS", "bogus"),
            ("EFFECTCRAFT_SWARM_PREVIEW_ROI_MIN_SAVING_PERMILLE", "99999"),
            ("EFFECTCRAFT_SWARM_PREVIEW_RECEIPT", "json"),
            ("EFFECTCRAFT_SWARM_PREVIEW_RECEIPT_FIELDS", "roi_accepted, nope ,camera_memo_hits"),
        ]);
        assert!(cfg.enabled);
        assert_eq!(cfg.stale_grace_ms, 3_000, "invalid grace keeps the default");
        assert_eq!(cfg.roi_min_saving_permille, 1000, "clamped");
        assert_eq!(cfg.receipt_fields, ["roi_accepted", "camera_memo_hits"]);
    }

    #[test]
    fn receipts_are_customizable_in_format_and_fields() {
        let counters = Counters { roi_accepted: 2, camera_memo_hits: 7, ..Counters::default() };
        let mut cfg = cfg_with(&[("EFFECTCRAFT_SWARM_PREVIEW", "1")]);
        assert_eq!(counters.receipt(&cfg), None, "off by default");
        cfg.receipt = ReceiptFormat::Kv;
        cfg.receipt_fields = vec!["camera_memo_hits", "roi_accepted"];
        assert_eq!(counters.receipt(&cfg).as_deref(), Some("camera_memo_hits=7 roi_accepted=2"));
        cfg.receipt = ReceiptFormat::Json;
        assert_eq!(counters.receipt(&cfg).as_deref(), Some("{\"camera_memo_hits\":7,\"roi_accepted\":2}"));
        cfg.receipt_fields = Vec::new();
        assert!(counters.receipt(&cfg).is_some_and(|r| r.contains("\"stale_bytes_released\":0")));
    }

    #[test]
    fn stale_release_needs_grace_and_no_live_use() {
        let cfg = cfg_with(&[("EFFECTCRAFT_SWARM_PREVIEW", "1"), ("EFFECTCRAFT_SWARM_PREVIEW_STALE_GRACE_MS", "3000")]);
        assert!(!stale_series_release(0, 2_999_999, false, false, &cfg), "inside grace");
        assert!(stale_series_release(0, 3_000_000, false, false, &cfg), "grace elapsed");
        assert!(!stale_series_release(0, 9_000_000, true, false, &cfg), "shown/requested");
        assert!(!stale_series_release(0, 9_000_000, false, true, &cfg), "queued/rendering");
        assert!(!stale_series_release(0, 9_000_000, false, false, &SwarmPreviewConfig::default()), "flag off");
    }

    #[test]
    fn roi_threshold_is_customizable() {
        let mut cfg = cfg_with(&[("EFFECTCRAFT_SWARM_PREVIEW", "1")]);
        assert_eq!(roi_decision(100, 25, &cfg), RoiDecision::Accept { saved_pixels: 75, saved_permille: 750 });
        cfg.roi_min_saving_permille = 800;
        assert_eq!(roi_decision(100, 25, &cfg), RoiDecision::Decline { saved_permille: 750 });
        assert_eq!(roi_decision(100, 100, &cfg), RoiDecision::Decline { saved_permille: 0 });
        assert_eq!(roi_decision(0, 0, &cfg), RoiDecision::Decline { saved_permille: 0 });
    }

    #[test]
    fn camera_memo_computes_once_and_evicts_oldest() {
        let mut memo = CameraMemo::new(2);
        let mut computes = 0;
        for key in [1u64, 1, 2, 1, 3, 2] {
            let v = memo.get_or_compute(key, || {
                computes += 1;
                key * 10
            });
            assert_eq!(v, key * 10);
        }
        assert_eq!(computes, 4, "1,2,3 then 2 again after eviction");
        assert_eq!(memo.counters.camera_memo_hits, 2);
        assert_eq!(memo.counters.camera_memo_misses, 4);
        assert_eq!(memo.counters.camera_memo_evictions, 2);
        let mut off = CameraMemo::new(0);
        assert_eq!(off.get_or_compute(1u64, || 5), 5);
        assert_eq!(off.counters.camera_memo_misses, 1);
    }
}
