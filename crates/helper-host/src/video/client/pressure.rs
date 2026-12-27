//! Validate optional helper timing data against the host's own packet history.
//! For AMF/QSV, count dependent submissions separately from fresh uploads.
//! A packet may spill to a later exchange slot after its VT callback, so
//! outstanding host packets bound (but need not equal) the VT backlog.
use super::PictureLayout;
use serde::Deserialize;

pub(super) fn auto_depth(bytes: u64) -> u64 {
    (128_u64 << 20).checked_div(bytes).unwrap_or(0).saturating_sub(1).min(8)
}

#[derive(Default)]
pub(super) struct Observed {
    replies: u64,
    fresh: u64,
    planar: u64,
    amf_qsv_dependencies: Option<u64>,
    slot_waits: u64,
    slot_time: std::time::Duration,
    peak: u64,
    tail: u64,
}

#[derive(Deserialize)]
struct Flushed {
    vt_frames: Option<u64>,
    vt_queue_v1: Option<Queue>,
    #[serde(default, deserialize_with = "super::probe::named_object")]
    vt_import_v1: Option<Import>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    slot_bytes: u64,
    scratch_bytes: u64,
    repacked_bytes: u64,
    fill_ns: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Queue {
    auto: bool,
    cap: u64,
    target: u64,
    trial: bool,
    peak: u64,
    forced: u64,
    forced_ns: u64,
    submit_ns: u64,
    pool_prefix: u64,
    pool_full: u64,
    pool_ns: u64,
    tail: u64,
    drain_ns: u64,
    windows: u64,
    sampled_depth: u64,
    sampled_mfps: u64,
    baseline_mfps: u64,
}

#[derive(Deserialize)]
struct Uploads {
    frames: Option<u64>,
    #[serde(default, deserialize_with = "super::probe::named_object")]
    amf_qsv_overlap_v1: Option<Overlap>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlap {
    ready: u64,
    ahead: u64,
    dependent: u64,
    fallback: u64,
    wait_ns: u64,
}

impl Observed {
    pub(super) fn amf_qsv() -> Self {
        Self { amf_qsv_dependencies: Some(0), ..Self::default() }
    }

    // Count the dispatched operation after retained-picture proof.
    // A sparse write still authorizes a full read of the exchange slot.
    pub(super) fn fresh_input(&mut self, planar: bool) {
        self.fresh += 1;
        self.planar += u64::from(planar);
    }

    pub(super) fn dependent_input(&mut self) {
        if let Some(count) = &mut self.amf_qsv_dependencies {
            *count += 1;
        }
    }

    fn overlap(&self, line: &str, dependencies: u64) -> Result<Option<String>, &'static str> {
        let done: Uploads = serde_json::from_str(line).map_err(|_| "invalid AMF/QSV upload receipt")?;
        let Some(q) = done.amf_qsv_overlap_v1 else { return Ok(None) };
        // Frame zero has no preceding write. A ready write can precede
        // either input type. Only fresh uploads can use the spare.
        let transitions = self.replies.saturating_sub(1);
        let fresh = u128::from(q.ahead) + u128::from(q.fallback);
        if done.frames != Some(self.replies)
            || dependencies > transitions
            || q.dependent > dependencies
            || fresh > u128::from(transitions - dependencies)
            || fresh + u128::from(q.ready) + u128::from(q.dependent) != u128::from(transitions)
            || (self.replies == 0 && q.wait_ns != 0)
        {
            return Err("inconsistent AMF/QSV upload receipt");
        }
        Ok(Some(format!(
            "AMF/QSV helper reported {} inputs, {} reads ahead, {} writes ready, {} dependent waits, {} spare refusals, write waits {} ns, host slot waits {} ({} ns)",
            self.replies,
            q.ahead,
            q.ready,
            q.dependent,
            q.fallback,
            q.wait_ns,
            self.slot_waits,
            self.slot_time.as_nanos()
        )))
    }

    pub(super) fn slot_wait(&mut self, elapsed: std::time::Duration) {
        self.slot_waits += 1;
        self.slot_time = self.slot_time.saturating_add(elapsed);
    }

    pub(super) fn packets(&mut self, frame: Option<u64>, held: u64, count: u64) {
        if frame.is_some() {
            self.replies += 1;
            self.peak = self.peak.max(held);
        } else {
            self.tail = count;
        }
    }

    fn import(&self, report: Import, picture: PictureLayout) -> Result<String, &'static str> {
        let slot = u128::from(self.fresh) * u128::from(picture.len);
        let planar = u128::from(self.planar) * u128::from(picture.len);
        let chroma = planar / 3;
        // Planar Main10 also shifts every luma word in place. Surface
        // validation reads padding bits but never rewrites the samples.
        let repacked = if picture.bit_depth == 10 { planar } else { chroma };
        if self.fresh > self.replies
            || u128::from(report.slot_bytes) != slot
            || u128::from(report.scratch_bytes) != chroma
            || u128::from(report.repacked_bytes) != repacked
            || (self.fresh == 0 && report.fill_ns != 0)
        {
            return Err("inconsistent VT import receipt");
        }
        Ok(format!(
            "VT helper reported {} fresh inputs ({} planar), {} repeats, {slot} B read from slots, {chroma} B copied to scratch, {repacked} B repacked, fill {} ns",
            self.fresh, self.planar, self.replies - self.fresh, report.fill_ns
        ))
    }

    pub(super) fn summary(&self, line: &str, delay: u64, picture: PictureLayout) -> Result<Option<String>, &'static str> {
        if let Some(dependencies) = self.amf_qsv_dependencies {
            return self.overlap(line, dependencies);
        }
        let done: Flushed = serde_json::from_str(line).map_err(|_| "invalid VT queue receipt")?;
        if (done.vt_queue_v1.is_some() || done.vt_import_v1.is_some()) && done.vt_frames != Some(self.replies) {
            return Err("inconsistent VT frame count");
        }
        let import = done.vt_import_v1.map(|report| self.import(report, picture)).transpose()?;
        let Some(q) = done.vt_queue_v1 else { return Ok(import) };
        let live = self.replies.saturating_sub(1);
        if q.cap != delay
            || !(1..=8).contains(&q.cap)
            || !(1..=q.cap).contains(&q.target)
            || q.peak > self.peak
            || q.tail > self.tail.min(q.peak)
            || q.forced > live
            || q.pool_full > live
            || q.pool_prefix > live
            || (q.forced == 0 && q.forced_ns != 0)
            || (q.pool_full == 0 && q.pool_prefix == 0 && q.pool_ns != 0)
            || q.windows > live.saturating_sub(q.cap) / 32
            || (q.windows < 2 && q.baseline_mfps != 0)
            || (q.auto && q.windows == 0 && q.target != 1)
            || (q.auto && q.cap == 1 && q.windows != 0)
            || q.sampled_depth > q.cap
            || (q.windows == 0) != (q.sampled_depth == 0)
            || (q.windows == 0 && (q.trial || q.sampled_mfps != 0 || q.baseline_mfps != 0))
            || (q.trial && q.target <= q.sampled_depth)
            || (!q.auto && (q.target != q.cap || q.windows != 0))
            || (q.auto && auto_depth(picture.len) != q.cap)
        {
            return Err("inconsistent VT queue receipt");
        }
        let mode = if q.auto { "auto" } else { "fixed" };
        let trial = if q.trial { " (trial)" } else { "" };
        let mut text = format!(
            "VT helper reported {mode} depth {}/{}{}, peak pending {}, submit {} ns, forced {} ({} ns), pool prefix {} full {} ({} ns), tail {} ({} ns)",
            q.target, q.cap, trial, q.peak, q.submit_ns, q.forced, q.forced_ns, q.pool_prefix, q.pool_full, q.pool_ns, q.tail, q.drain_ns
        );
        if q.windows != 0 {
            let fps = |rate: u64| format!("{}.{:03} fps", rate / 1000, rate % 1000);
            text.push_str(&format!(", {} windows, last depth {} at {}", q.windows, q.sampled_depth, fps(q.sampled_mfps)));
            if q.baseline_mfps != 0 {
                text.push_str(&format!(", baseline {}", fps(q.baseline_mfps)));
            }
        }
        text.push_str(&format!(", host slot waits {} ({} ns)", self.slot_waits, self.slot_time.as_nanos()));
        if let Some(import) = import {
            text.push_str(", ");
            text.push_str(&import);
        }
        Ok(Some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::wire::Codec;
    use serde_json::json;

    #[test]
    fn read_ahead_is_bounded_by_independent_uploads_after_frame_zero() {
        let mut observed = Observed::amf_qsv();
        for i in 0..4 {
            observed.packets(Some(i), 1, 1);
        }
        observed.dependent_input();
        observed.dependent_input();
        observed.packets(None, 0, 1);
        let receipt = json!({"frames":4, "amf_qsv_overlap_v1":{"ready":1, "ahead":1, "dependent":1, "fallback":0, "wait_ns":99}});
        let picture = PictureLayout::new(Codec::H264, "high", 128, 128).unwrap();
        let summary = |v: &serde_json::Value| observed.summary(&v.to_string(), 1, picture);
        assert!(summary(&receipt).unwrap().is_some());
        assert!(summary(&json!({"frames":4})).unwrap().is_none());
        for (pointer, value) in [("/frames", 3), ("/amf_qsv_overlap_v1/ready", u64::MAX), ("/amf_qsv_overlap_v1/ahead", 0)] {
            let mut bad = receipt.clone();
            *bad.pointer_mut(pointer).unwrap() = json!(value);
            assert!(summary(&bad).is_err());
        }
        let mut impossible = receipt;
        impossible["amf_qsv_overlap_v1"]["dependent"] = json!(0);
        impossible["amf_qsv_overlap_v1"]["ahead"] = json!(2);
        assert!(summary(&impossible).is_err());
    }

    #[test]
    fn import_distinguishes_main10_repacking_from_retained_surfaces_without_queue_timing() {
        let picture = PictureLayout::new(Codec::Hevc, "main10", 3840, 2160).unwrap();
        let mut observed = Observed::default();
        observed.fresh_input(false);
        observed.dependent_input();
        observed.fresh_input(true);
        for i in 0..3 {
            observed.packets(Some(i), 0, 1);
        }
        let summary = |v: &serde_json::Value| observed.summary(&v.to_string(), 1, picture);
        let len = picture.len;
        let receipt = json!({"vt_frames":3, "vt_import_v1":{
            "slot_bytes":2 * len, "scratch_bytes":len / 3, "repacked_bytes":len, "fill_ns":9
        }});
        assert!(summary(&receipt).unwrap().unwrap().contains("2 fresh inputs (1 planar)"));
        assert!(summary(&json!({"vt_frames":3})).unwrap().is_none());
        for (pointer, value) in [
            ("/vt_frames", 2),
            ("/vt_import_v1/slot_bytes", 3 * len),
            ("/vt_import_v1/scratch_bytes", 0),
            ("/vt_import_v1/repacked_bytes", len / 3),
        ] {
            let mut bad = receipt.clone();
            *bad.pointer_mut(pointer).unwrap() = json!(value);
            assert!(summary(&bad).is_err(), "{pointer}");
        }
        assert!(summary(&json!({"vt_frames":3, "vt_import_v1":null})).is_err());
    }

    #[test]
    fn spill_is_allowed_but_invented_depth_frames_and_waits_are_not() {
        let mut observed = Observed::default();
        for i in 0..50 {
            observed.packets(Some(i), i.min(2), 1);
        }
        observed.packets(None, 0, 2);
        let receipt = json!({"vt_frames":50, "vt_queue_v1":{
            "auto":true, "cap":4, "target":2, "trial":true, "peak":1,
            "forced":20, "forced_ns":4000, "submit_ns":300, "pool_prefix":0, "pool_full":0, "pool_ns":0,
            "tail":1, "drain_ns":100, "windows":1, "sampled_depth":1, "sampled_mfps":75000, "baseline_mfps":0
        }});
        let picture = PictureLayout::new(Codec::Hevc, "main10", 3840, 2160).unwrap();
        let summary = |v: &serde_json::Value| observed.summary(&v.to_string(), 4, picture);
        assert!(summary(&receipt).unwrap().unwrap().contains("trial"));
        assert!(summary(&json!({"vt_frames":50})).unwrap().is_none());
        let mut wrong = receipt.clone();
        wrong["vt_frames"] = json!(51);
        assert!(summary(&wrong).is_err());
        for (field, value) in [("cap", 8), ("target", 5), ("peak", 3), ("forced", 50), ("pool_ns", 10), ("tail", 2), ("windows", 4)] {
            let mut wrong = receipt.clone();
            wrong["vt_queue_v1"][field] = json!(value);
            assert!(summary(&wrong).is_err(), "{field}");
        }
    }
}
