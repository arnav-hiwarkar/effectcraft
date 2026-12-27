//! Bind the bridge's live forced-IDR trial to the accepted open. An installed
//! encoder can report which route it ran, but cannot attest physical execution.

use super::{Codec, EncodeParams, NvencCq, Opened, PictureLayout};

#[derive(serde::Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum LiveProbe {
    #[serde(rename = "forced_idr")]
    ForcedIdr { codec: Codec, width: u32, height: u32, rate: [u32; 2], keyint: u32, checked_packets: u32 },
}

/// Evidence reported by the process bridge. The hardware API cannot be
/// independently attested from these observations.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NvencTrial {
    requested: String,
    requested_lookahead: u32,
    probe_sessions: u32,
    evidence: String,
    observed_future_distance: Option<u32>,
    driver_readback: bool,
    quality_verified: bool,
}

impl NvencTrial {
    fn consistent(&self) -> bool {
        if self.driver_readback || self.quality_verified {
            return false;
        }
        let expected = match self.requested.as_str() {
            "control" => (0, 1, "control_only", None),
            "spatial" | "temporal" => (0, 4, "repeatable_slice_length_change", None),
            "lookahead" => (2, 8, "repeatable_slice_length_change", Some(2)),
            "lookahead3" => (3, 8, "repeatable_slice_length_change", Some(3)),
            "temporal-lookahead" => (2, 10, "independent_aq_and_future_slice_changes", Some(2)),
            _ => return false,
        };
        expected == (self.requested_lookahead, self.probe_sessions, self.evidence.as_str(), self.observed_future_distance)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NvencTail {
    frames: u64,
    held: u64,
    movie_inputs: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CqEvidence {
    comparison_quality: u8,
    comparison: [u32; 3],
    requested: [u32; 3],
}

impl CqEvidence {
    fn responds_to(&self, target: u8) -> bool {
        if self.comparison_quality != (if target < 26 { 49 } else { 4 }) || !self.requested.iter().chain(&self.comparison).all(|n| (3..=4_194_304).contains(n))
        {
            return false;
        }
        let bytes = |lengths: [u32; 3]| lengths.into_iter().map(u64::from).sum::<u64>();
        bytes(self.requested).cmp(&bytes(self.comparison)) == self.comparison_quality.cmp(&target)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CompactProbe {
    inputs: u32,
    readback: [u32; 2],
    #[serde(default, deserialize_with = "hold_frames")]
    hold_frames: Option<u64>,
}

// Absence denotes a normal compact session. Reject explicit nulls.
fn hold_frames<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VaapiQueue {
    async_depth: u8,
    extra_hw_frames: u8,
    extra_visible_bytes: u64,
    surface: String,
    driver_readback: bool,
    #[serde(default, deserialize_with = "hold_frames")]
    pub(super) hold_frames: Option<u64>,
}

impl VaapiQueue {
    fn matches(&self, p: &EncodeParams, depth: u8) -> bool {
        let Ok(layout) = PictureLayout::new(p.codec, &p.profile, p.width, p.height) else { return false };
        matches!((p.codec, p.profile.as_str(), depth), (Codec::H264, "high", 8) | (Codec::Hevc, "main", 8) | (Codec::Hevc, "main10", 10))
            && self.surface == layout.surface_layout().name()
            && !self.driver_readback
            && matches!(self.async_depth, 1 | 2 | 4)
            && self.extra_hw_frames == self.async_depth + 2
            && self.extra_visible_bytes <= 128 << 20
            && layout.len.checked_mul(u64::from(self.extra_hw_frames)) == Some(self.extra_visible_bytes)
    }
}

// Require named units. Deserializing a struct directly would also accept
// an unlabelled positional array.
pub(super) fn named_object<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = Option<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named video probe object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    d.deserialize_map(Object::<T>(std::marker::PhantomData))
}

// These bridges never negotiate regional maps or per-picture quantizers.
// A claim can be attached to a delayed packet, not just the input ack.
// Inspect the original JSON before extensions disappear from VideoReply.
// Unit fields allow only absent/null readback. Typed decoding also rejects
// duplicates, including an affirmative claim followed by null.
pub(super) fn claims_picture_controls(json: &str) -> bool {
    // Ordinary frame acks contain none of these strings. Escaped keys must
    // still go through the decoder. Never keep a second copy of frame JSON.
    if !json.contains("roi") && !json.contains("qp") && !json.contains('\\') {
        return false;
    }
    #[derive(serde::Deserialize)]
    struct Evidence {
        #[serde(default, rename = "roi", alias = "requested_roi")]
        _roi: (),
        #[serde(default, rename = "applied_roi", alias = "roi_applied")]
        _applied: (),
        #[serde(default, rename = "roi_readback", alias = "roi_evidence")]
        _readback: (),
        #[serde(default, rename = "qp_map", alias = "applied_qp_map")]
        _map: (),
        #[serde(default, rename = "qp_map_readback")]
        _map_readback: (),
        #[serde(default, rename = "picture_qp", alias = "applied_picture_qp")]
        _picture: (),
        #[serde(default, rename = "picture_qp_readback")]
        _picture_readback: (),
        #[serde(default, rename = "packets")]
        _packets: Vec<Evidence>,
    }
    serde_json::from_str::<Evidence>(json).is_err()
}

// Never downgrade a malformed extension to a legacy reply. Check the raw
// receipt first with typed deserialization so duplicate fields also fail.
pub(super) fn claims_bridge(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).is_ok_and(|v| {
        [
            "requested_rate",
            "applied_rate",
            "rate_readback",
            "probe_frames",
            "probe_inputs",
            "b1_probe",
            "picture_capabilities_v1",
            "surface_patch_v1",
            "planar_repeat_v1",
            "live_probe",
            "requested_mode",
            "requested_intel",
            "applied_intel",
            "intel_readback",
            "nvenc_trial",
            "nvenc_cq_probe",
            "nvenc_tail",
            "d3d11va_verified_frames",
            "mf_compact",
            "mf_b_pts",
            "requested_vaapi",
            "flush_reuse_bytes",
        ]
        .iter()
        .any(|key| v.get(key).is_some())
    })
}

// One open only. Borrowing both inputs prevents a validated trial from
// authorizing a different device, request or subsequent helper session.
pub(super) struct CheckedLaunch<'a> {
    opened: &'a Opened,
    params: &'a EncodeParams,
    depth: u8,
    checked_packets: bool,
}

impl CheckedLaunch<'_> {
    pub(super) fn flush_reuse_bytes(self) -> Option<u64> {
        let bridge = self.opened.bridge.as_ref()?;
        let bytes = bridge.flush_reuse_bytes?;
        let p = self.params;
        if !bridge.matches_session(&p.device, &p.profile, self.depth) {
            return None;
        }
        if !self.checked_packets {
            self.opened.live_packets(&p.device, p)?;
        }
        Some(bytes)
    }
}

impl Opened {
    pub(super) fn checked_launch<'a>(
        &'a self,
        p: &'a EncodeParams,
        depth: u8,
        trial: Option<&std::ffi::OsStr>,
        cq: Option<NvencCq>,
        tail: Option<&str>,
    ) -> Option<CheckedLaunch<'a>> {
        if !self.matches_nvenc_trial(trial, p, depth) || !self.matches_nvenc_cq(cq, p, depth) || !self.matches_nvenc_tail(tail, p, depth) {
            return None;
        }
        // Each positive match above already checked live_packets. An
        // absent setting only verifies the absence of unsolicited evidence.
        let checked_packets = trial.is_some() || cq.is_some() || tail.is_some();
        Some(CheckedLaunch { opened: self, params: p, depth, checked_packets })
    }

    pub(super) fn matches_nvenc_tail(&self, requested: Option<&str>, p: &EncodeParams, depth: u8) -> bool {
        let reported = self.bridge.as_ref().and_then(|bridge| bridge.nvenc_tail.as_ref());
        match (requested, reported) {
            (None, None) => true,
            (Some(arg), Some(tail)) => arg == format!("{}:{}", tail.frames, tail.held) && self.confirmed_nvenc_tail(p, depth).is_some(),
            _ => false,
        }
    }

    /// One black raw input feeds the probe. The held span includes its
    /// first real movie picture, so only held - 1 writes may be omitted.
    pub fn confirmed_nvenc_tail(&self, p: &EncodeParams, depth: u8) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        let tail = bridge.nvenc_tail.as_ref()?;
        if !(2..=600).contains(&tail.held)
            || !(tail.held..=u64::from(u32::MAX)).contains(&tail.frames)
            || tail.movie_inputs != tail.frames - tail.held + 1
            || bridge.probe_inputs != Some(1)
            || self.delay != 8
            || self.reorder != 0
            || p.keyint < 2
            || !matches!((p.codec, p.profile.as_str(), depth), (Codec::H264, "high", 8) | (Codec::Hevc, "main", 8) | (Codec::Hevc, "main10", 10))
            || bridge.requested_mode.is_some()
            || bridge.requested_intel.is_some()
            || bridge.nvenc_trial.is_some()
            || bridge.b1_probe.is_some()
            || bridge.nvenc_cq_probe.is_some()
            || bridge.requested_rate.nvenc_cq.is_some()
            || bridge.confirmed_request("nvenc", &p.profile, depth, p.bitrate_kbps) != Some("VBR")
        {
            return None;
        }
        Some(("VBR", self.live_packets("nvenc", p)?))
    }

    pub(super) fn matches_nvenc_cq(&self, target: Option<NvencCq>, p: &EncodeParams, depth: u8) -> bool {
        let Some(bridge) = &self.bridge else { return target.is_none() };
        let rate = &bridge.requested_rate;
        let Some(target) = target else {
            return rate.nvenc_cq.is_none() && bridge.nvenc_cq_probe.is_none() && rate.mode != "vbr_cq";
        };
        p.codec == Codec::Hevc
            && matches!((p.profile.as_str(), depth), ("main", 8) | ("main10", 10))
            && p.bitrate_kbps == 0
            && p.keyint >= 2
            && self.delay == 8
            && self.reorder == 0
            && self.live_packets("nvenc", p) == Some(3)
            && bridge.matches_session("nvenc", &p.profile, depth)
            && bridge.probe_inputs == Some(1)
            && bridge.requested_mode.is_none()
            && bridge.requested_intel.is_none()
            && bridge.nvenc_trial.is_none()
            && bridge.cqp_probe.is_none()
            && rate.mode == "vbr_cq"
            && rate.hevc_cqp.is_none()
            && rate.nvenc_cq == Some(target)
            && rate.average_kbps == 0
            && rate.peak_kbps == target.peak_kbps
            && rate.buffer_kbits == target.peak_kbps
            && bridge.nvenc_cq_probe.as_ref().is_some_and(|probe| probe.responds_to(target.quality))
    }

    pub(super) fn matches_nvenc_trial(&self, requested: Option<&std::ffi::OsStr>, p: &EncodeParams, depth: u8) -> bool {
        let reported = self.bridge.as_ref().and_then(|bridge| bridge.nvenc_trial.as_ref());
        match (requested, reported) {
            (None, None) => true,
            (Some(name), Some(trial)) => name == trial.requested.as_str() && self.confirmed_probe("nvenc", p, depth).is_some(),
            _ => false,
        }
    }

    /// Only fixed descriptions of validated observations reach the job log.
    pub fn nvenc_observation(&self) -> Option<&'static str> {
        let trial = self.bridge.as_ref()?.nvenc_trial.as_ref()?;
        match trial.requested.as_str() {
            "control" => Some("NVENC control only"),
            "spatial" => Some("spatial AQ requested, repeatable probe slice size change"),
            "temporal" => Some("temporal AQ requested, repeatable probe slice size change"),
            "lookahead" => Some("lookahead requested, repeatable response two pictures before the probe input changed"),
            "lookahead3" => Some("lookahead requested, repeatable response three pictures before the probe input changed"),
            "temporal-lookahead" => Some("temporal AQ and lookahead requested, independent size responses including a two-picture lead"),
            _ => None,
        }
    }

    // Compare the entire request against the operator's launch setting.
    // A self-consistent CBR echo cannot stand in for a VBR request.
    pub(super) fn matches_bridge_rate(&self, requested: Option<&std::ffi::OsStr>, p: &EncodeParams, depth: u8) -> bool {
        let Some(bridge) = self.bridge.as_ref() else { return false };
        let expected = match requested {
            None => "VBR",
            Some(mode) if mode == "vbr" => "VBR",
            Some(mode) if mode == "cbr" => "CBR",
            _ => return false,
        };
        // Held VAAPI has a separate duration check after open, but its
        // requested rate must still agree with the launch environment.
        bridge.bitrate_request(&p.device, &p.profile, depth, p.bitrate_kbps) == Some(expected)
    }

    /// An old helper can lack a probe. A contradictory live claim from
    /// the selected device is instead a protocol failure.
    pub fn reported_live_probe(&self) -> bool {
        self.bridge.as_ref().is_some_and(|b| b.live_probe.is_some())
    }

    /// Return the requested rate mode and number of validated probe packets.
    /// The v1 bridge buffers exactly its delay beyond the second IDR. One
    /// reordered picture needs a fourth packet to exercise the B picture too.
    pub fn confirmed_probe(&self, api: &str, p: &EncodeParams, depth: u8) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        // Compact and cloned probes have separate input contracts.
        if bridge.mf_b_pts.is_some()
            || bridge.requested_mode.is_some()
            || bridge.b1_probe.is_some()
            || bridge.mf_compact.is_some()
            || bridge.nvenc_tail.is_some()
            || bridge.probe_inputs.is_some_and(|n| n != bridge.probe_frames)
        {
            return None;
        }
        let mode = bridge.confirmed_request(api, &p.profile, depth, p.bitrate_kbps)?;
        Some((mode, self.live_packets(api, p)?))
    }

    /// The retained encoder must have closed the P/B pair before the
    /// second IDR. Require the B picture's presentation index, never just
    /// a requested decode lead or a count of accepted input pictures.
    pub fn take_mf_b1_probe(&mut self, p: &EncodeParams) -> Option<[Vec<u8>; 4]> {
        let bridge = self.bridge.as_ref()?;
        if p.codec != Codec::H264
            || p.profile != "high"
            || p.keyint < 3
            || self.reorder != 1
            || self.delay != 8
            || bridge.mf_compact.is_some()
            || bridge.probe_inputs != Some(bridge.probe_frames)
            || self.live_packets("mf", p) != Some(4)
            || bridge.confirmed_request("mf", &p.profile, 8, p.bitrate_kbps)? != "VBR"
        {
            return None;
        }
        self.take_b1_samples()
    }

    /// A single probe input and one movie input are separate contracts.
    /// Bind the movie tail to the requested duration before submitting pixels.
    pub fn confirmed_held_vaapi(&self, p: &EncodeParams, depth: u8, frames: u64) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        if !(2..=600).contains(&frames)
            || bridge.vaapi_hold() != Some(frames)
            || bridge.b1_probe.is_some()
            || bridge.nvenc_cq_probe.is_some()
            || bridge.requested_rate.nvenc_cq.is_some()
            || bridge.probe_inputs != Some(1)
            || bridge.requested_intel.is_some()
            || bridge.requested_mode.is_some()
            || !self.surface
            || self.reorder != 0
            || self.delay != 8
        {
            return None;
        }
        let mode = bridge.bitrate_request("vaapi", &p.profile, depth, p.bitrate_kbps)?;
        Some((mode, self.live_packets("vaapi", p)?))
    }

    /// A smaller readback is valid only on the separately requested MF path.
    /// Require one raw black picture in addition to the three checked markers.
    pub fn confirmed_compact_mf(&self, p: &EncodeParams) -> Option<(&'static str, u32)> {
        self.compact_mf(p, None)
    }

    /// Only use this after the held MF open has been confirmed. Surface
    /// repeats also need their own negotiated capability on the live job.
    pub fn held_mf_surface(&self) -> bool {
        self.surface
            && self
                .bridge
                .as_ref()
                .is_some_and(|bridge| bridge.provider.eq_ignore_ascii_case("mf") && bridge.mf_compact.as_ref().is_some_and(|probe| probe.hold_frames.is_some()))
    }

    /// A finite movie hold requires an exact count and explicit selection.
    pub fn confirmed_held_mf(&self, p: &EncodeParams, frames: u64) -> Option<(&'static str, u32)> {
        if !(2..=600).contains(&frames) {
            return None;
        }
        self.compact_mf(p, Some(frames))
    }

    fn compact_mf(&self, p: &EncodeParams, frames: Option<u64>) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        let compact = bridge.mf_compact.as_ref()?;
        if self.reorder != 0 || compact.hold_frames != frames || bridge.probe_inputs.is_some_and(|n| n != compact.inputs) {
            return None;
        }
        let mode = bridge.confirmed_request("mf", &p.profile, 8, p.bitrate_kbps)?;
        let checked = self.live_packets("mf", p)?;
        let expected = [p.width, p.height].map(|n| n.div_ceil(8) * 2);
        (compact.inputs == checked + 1 && self.delay == 8 && compact.readback == expected).then_some((mode, checked))
    }

    pub(super) fn matches_cqp_launch(&self, api: &str, p: &EncodeParams, depth: u8, mode: Option<&str>, qp: u8) -> bool {
        if let Some(mode) = mode {
            return self.confirmed_mode(api, p, depth, mode, Some(qp));
        }
        let Some(bridge) = &self.bridge else { return false };
        // Plain CQP submits the entire preroll. Only an explicitly selected
        // clone or surface preset can account for fewer input pictures.
        bridge.requested_mode.is_none()
            && bridge.requested_intel.is_none()
            && bridge.probe_inputs.is_none_or(|count| count == bridge.probe_frames)
            && self.live_packets(api, p) == Some(3)
    }

    /// Validate the operator selection after open. For CQP the caller must
    /// also use open_cqp_encoder_bounded to verify the three actual samples.
    pub fn confirmed_mode(&self, api: &str, p: &EncodeParams, depth: u8, mode: &str, qp: Option<u8>) -> bool {
        let Some(bridge) = &self.bridge else { return false };
        if self.reorder != 0
            || self.live_packets(api, p) != Some(3)
            || bridge.b1_probe.is_some()
            || bridge.requested_intel.is_some()
            || bridge.requested_mode.as_deref() != Some(mode)
        {
            return false;
        }
        // Only a VAAPI surface trial can repeat an uploaded probe. Older
        // direct trials predate probe_inputs and must not claim this mode.
        if api.eq_ignore_ascii_case("vaapi") {
            if !mode.starts_with("surface-") || self.delay != 8 || !self.surface || bridge.probe_inputs != Some(1) || bridge.requested_vaapi.is_none() {
                return false;
            }
        } else if mode.starts_with("surface-") {
            return false;
        } else if mode.starts_with("clone-") {
            if bridge.probe_inputs != Some(1) {
                return false;
            }
        } else if bridge.probe_inputs.is_some_and(|count| count != bridge.probe_frames) {
            return false;
        }
        match qp {
            Some(qp) => mode.ends_with("-cqp") && p.codec == Codec::Hevc && p.bitrate_kbps == 0 && bridge.matches_cqp(api, &p.profile, depth, qp),
            None => mode.ends_with("-vbr") && bridge.confirmed_request(api, &p.profile, depth, p.bitrate_kbps) == Some("VBR"),
        }
    }

    /// Identify the trial even after the bounded probe payload is released.
    pub fn b1_requested(&self) -> bool {
        self.bridge.as_ref().is_some_and(|bridge| {
            bridge.mf_b_pts.is_some() || bridge.b1_probe.is_some() || bridge.requested_mode.as_deref().is_some_and(|m| m.starts_with("b1-"))
        })
    }

    /// Release all four samples after binding the signed framecrc clock to
    /// the selected session. The caller must verify the slice types and
    /// configuration before it submits a movie frame.
    pub fn take_b1_probe(&mut self, api: &str, p: &EncodeParams, depth: u8, mode: &str) -> Option<[Vec<u8>; 4]> {
        let bridge = self.bridge.as_ref()?;
        let supported = if api.eq_ignore_ascii_case("nvenc") {
            mode == "b1-default-vbr"
        } else {
            (api.eq_ignore_ascii_case("qsv") || api.eq_ignore_ascii_case("amf")) && mode != "b1-default-vbr"
        };
        if !supported
            || bridge.requested_rate.nvenc_cq.is_some()
            || bridge.nvenc_trial.is_some()
            || bridge.nvenc_cq_probe.is_some()
            || bridge.nvenc_tail.is_some()
            || !mode.starts_with("b1-")
            || !mode.ends_with("-vbr")
            || p.keyint < 3
            || self.reorder != 1
            || self.delay != 8
            || self.live_packets(api, p) != Some(4)
            || bridge.probe_inputs != Some(bridge.probe_frames)
            || bridge.requested_intel.is_some()
            || bridge.requested_mode.as_deref() != Some(mode)
            || bridge.confirmed_request(api, &p.profile, depth, p.bitrate_kbps) != Some("VBR")
        {
            return None;
        }
        self.take_b1_samples()
    }

    fn take_b1_samples(&mut self) -> Option<[Vec<u8>; 4]> {
        let packets = self.bridge.as_mut()?.b1_probe.take()?;
        let mut samples = [const { Vec::new() }; 4];
        let mut remaining = 512 * 1024usize;
        for ((out, (pts, dts, data)), expected) in samples.iter_mut().zip(packets).zip([(0, -1), (2, 0), (1, 1), (3, 2)]) {
            if (pts, dts) != expected || data.len() > remaining.div_ceil(3) * 4 {
                return None;
            }
            *out = super::base64_decode(&data).filter(|s| !s.is_empty())?;
            remaining = remaining.checked_sub(out.len())?;
        }
        Some(samples)
    }

    fn live_packets(&self, api: &str, p: &EncodeParams) -> Option<u32> {
        let bridge = self.bridge.as_ref()?;
        if bridge.job != self.job || self.vt_quality_permille.is_some() {
            return None;
        }
        if let Some(queue) = &bridge.requested_vaapi
            && (!api.eq_ignore_ascii_case("vaapi") || !queue.matches(p, bridge.bit_depth))
        {
            return None;
        }
        let &LiveProbe::ForcedIdr { codec, width, height, rate, keyint, checked_packets } = bridge.live_probe.as_ref()?;
        let expected_packets = if let Some(trial) = &bridge.nvenc_trial {
            // Trials force a second IDR at index six and buffer eight
            // more pictures. Never infer a trial from packet count alone.
            if !api.eq_ignore_ascii_case("nvenc")
                || bridge.requested_mode.is_some()
                || bridge.confirmed_request(api, &p.profile, bridge.bit_depth, p.bitrate_kbps) != Some("VBR")
                || self.reorder != 0
                || self.delay != 8
                || keyint < 7
                || bridge.requested_intel.is_some()
                || !trial.consistent()
            {
                return None;
            }
            7
        } else {
            3 + self.reorder.min(1)
        };
        // Only the Media Foundation trial verifies every forced-IDR packet
        // by round-tripping it through the same D3D11 decoder session.
        let mf = api.eq_ignore_ascii_case("mf");
        if bridge.d3d11va_verified_frames != mf.then_some(checked_packets)
            || (!mf && bridge.mf_compact.is_some())
            || bridge.mf_b_pts != (mf && self.reorder == 1).then_some(1)
            || (mf && (bridge.bit_depth != 8 || bridge.requested_intel.is_some() || bridge.requested_mode.is_some()))
            || !self.hardware
            || p.vt_quality_permille.is_some()
            || !p.device.eq_ignore_ascii_case(api)
            || (codec, width, height, rate, keyint) != (p.codec, p.width, p.height, p.rate, p.keyint)
            || self.reorder > 1
            || checked_packets != expected_packets
            || checked_packets.checked_add(self.delay)? != bridge.probe_frames
        {
            return None;
        }
        Some(checked_packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::wire::{Colour, ColourRange};
    use serde_json::json;

    #[test]
    fn a_slice_or_rate_probe_cannot_attest_regional_controls_on_movie_packets() {
        for claim in [
            r#"{"op":"encode.opened","applied_roi":true}"#,
            r#"{"op":"encode.packets","frame":8,"packets":[{"pts":0,"qp_map":[]}]}"#,
            r#"{"op":"encode.packets","frame":null,"packets":[{},{"r\u006fi_readback":{"delta":-1}}]}"#,
            r#"{"op":"encode.flushed","picture_qp":23,"picture_qp":null}"#,
        ] {
            assert!(claims_picture_controls(claim));
        }
        assert!(!claims_picture_controls(r#"{"requested_rate":{"hevc_cqp":22},"applied_roi":null,"roi_readback":null}"#));
        assert!(!claims_picture_controls(r#"{"frame":null,"packets":[{"pts":7,"note":"roi"}]}"#));
    }

    #[test]
    fn tail_receipt_binds_physical_input_count_to_the_exact_movie_and_final_run() {
        let p = EncodeParams {
            device: "nvenc".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 16000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let receipt = json!({
            "job":1,"provider":"nvenc","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,
            "requested_rate":{"mode":"vbr","average_kbps":16000,"peak_kbps":32000,"buffer_kbits":32000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":3},
            "nvenc_tail":{"frames":300,"held":282,"movie_inputs":19}
        });
        let session = |value| Opened {
            bridge: Some(serde_json::from_value(value).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        let opened = session(receipt.clone());
        assert!(opened.matches_nvenc_tail(Some("300:282"), &p, 10));
        assert!(!opened.matches_nvenc_tail(Some("300:281"), &p, 10));
        assert!(!opened.matches_nvenc_tail(Some("301:282"), &p, 10));
        assert!(!opened.matches_nvenc_tail(None, &p, 10));
        assert!(opened.confirmed_probe("nvenc", &p, 10).is_none());
        for (path, bad) in [
            ("/nvenc_tail", json!(null)),
            ("/nvenc_tail/movie_inputs", json!(18)),
            ("/probe_inputs", json!(11)),
            ("/live_probe/checked_packets", json!(1)),
            ("/requested_rate/mode", json!("cbr")),
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(path).unwrap() = bad;
            assert!(!session(changed).matches_nvenc_tail(Some("300:282"), &p, 10), "{path}");
        }
    }

    #[test]
    fn vaapi_hold_cannot_be_substituted_for_a_live_or_tuned_session() {
        let p = EncodeParams {
            device: "vaapi".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 12000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let bytes = u64::from(p.width) * u64::from(p.height) * 3;
        let receipt = json!({
            "job":1,"provider":"vaapi","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,
            "requested_rate":{"mode":"vbr","average_kbps":12000,"peak_kbps":24000,"buffer_kbits":24000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":3},
            "requested_vaapi":{"async_depth":1,"extra_hw_frames":3,"extra_visible_bytes":3*bytes,"surface":"p010le","driver_readback":false,"hold_frames":120}
        });
        let session = |value| Opened {
            bridge: serde_json::from_value(value).ok(),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        let mut opened = session(receipt.clone());
        assert!(opened.confirmed_held_vaapi(&p, 10, 120).is_some());
        assert!(opened.confirmed_held_vaapi(&p, 8, 120).is_none());
        assert!(opened.confirmed_held_vaapi(&p, 10, 119).is_none());
        assert!(opened.confirmed_probe("VAAPI", &p, 10).is_none());
        opened.surface = false;
        assert!(opened.confirmed_held_vaapi(&p, 10, 120).is_none());
        for count in [json!(null), json!(0), json!(601), json!("120")] {
            let mut bad = receipt.clone();
            bad["requested_vaapi"]["hold_frames"] = count;
            assert!(session(bad).confirmed_held_vaapi(&p, 10, 120).is_none());
        }
        let mut tuned = receipt.clone();
        tuned["requested_mode"] = json!("surface-lp1-vbr");
        let tuned = session(tuned);
        assert!(tuned.confirmed_held_vaapi(&p, 10, 120).is_none());
        assert!(!tuned.confirmed_mode("vaapi", &p, 10, "surface-lp1-vbr", None));
        let mut ordinary = receipt;
        ordinary["requested_vaapi"].as_object_mut().unwrap().remove("hold_frames");
        ordinary["probe_inputs"] = json!(11);
        let ordinary = session(ordinary);
        assert!(ordinary.confirmed_probe("vaapi", &p, 10).is_some());
        assert!(ordinary.confirmed_held_vaapi(&p, 10, 120).is_none());
    }

    #[test]
    fn vaapi_surface_probe_needs_one_input_and_the_matching_profile_and_upload_budget() {
        let p = EncodeParams {
            device: "vaapi".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30, 1],
            bitrate_kbps: 0,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let mode = "surface-lp4-cqp";
        let bytes = u64::from(p.width) * u64::from(p.height) * 3;
        let receipt = json!({
            "job":1,"provider":"vaapi","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,"requested_mode":mode,
            "requested_rate":{"mode":"cqp","average_kbps":0,"peak_kbps":0,"buffer_kbits":0,"hevc_cqp":22,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30,1],"keyint":60,"checked_packets":3},
            "requested_vaapi":{"async_depth":2,"extra_hw_frames":4,"extra_visible_bytes":4*bytes,"surface":"p010le","driver_readback":false}
        });
        let accepts = |r| {
            let Ok(bridge) = serde_json::from_value(r) else { return false };
            let opened =
                Opened { bridge: Some(bridge), job: 1, surface: true, codec_config: vec![], delay: 8, reorder: 0, hardware: true, vt_quality_permille: None };
            opened.confirmed_mode("VAAPI", &p, 10, mode, Some(22))
        };
        assert!(accepts(receipt.clone()));
        for (key, value) in [
            ("probe_inputs", json!(11)),
            ("requested_mode", json!("surface-std4-cqp")),
            ("requested_vaapi", json!([2, 4, 4 * bytes, "p010le", false])),
            ("profile", json!("main")),
            ("bit_depth", json!(8)),
        ] {
            let mut stale = receipt.clone();
            stale[key] = value;
            assert!(!accepts(stale));
        }
        let mut missing = receipt.clone();
        missing.as_object_mut().unwrap().remove("requested_vaapi");
        assert!(!accepts(missing));
        for (key, value) in [("surface", json!("nv12")), ("driver_readback", json!(true)), ("extra_visible_bytes", json!(bytes)), ("async_depth", json!(1))] {
            let mut stale = receipt.clone();
            stale["requested_vaapi"][key] = value;
            assert!(!accepts(stale));
        }
        let mut large = receipt;
        large["requested_vaapi"] = json!({"async_depth":4,"extra_hw_frames":6,"extra_visible_bytes":6*bytes,"surface":"p010le","driver_readback":false});
        assert!(!accepts(large));
    }

    #[test]
    fn capped_quality_binds_the_peak_and_the_direction_of_live_probe_lengths() {
        let p = EncodeParams {
            device: "nvenc".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 0,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let target = NvencCq { quality: 18, peak_kbps: 30000 };
        let receipt = json!({
            "job":1,"provider":"nvenc","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,
            "requested_rate":{"mode":"vbr_cq","nvenc_cq":target,"average_kbps":0,"peak_kbps":30000,"buffer_kbits":30000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":3},
            "nvenc_cq_probe":{"comparison_quality":49,"comparison":[101,15,100],"requested":[450,21,443]}
        });
        let session = |value| Opened {
            bridge: Some(serde_json::from_value(value).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        for (path, array) in [("/requested_rate/nvenc_cq", json!([18, 30000])), ("/nvenc_cq_probe", json!([49, [101, 15, 100], [450, 21, 443]]))] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(path).unwrap() = array;
            assert!(serde_json::from_value::<super::super::BridgeReceipt>(changed).is_err());
        }
        let opened = session(receipt.clone());
        assert!(opened.matches_nvenc_cq(Some(target), &p, 10));
        assert!(!opened.matches_nvenc_cq(None, &p, 10));
        assert!(!opened.matches_nvenc_cq(Some(NvencCq { quality: 19, ..target }), &p, 10));
        assert!(!opened.matches_nvenc_cq(Some(target), &p, 8));
        for (path, value) in [
            ("/requested_rate/mode", json!("cqp")),
            ("/requested_rate/peak_kbps", json!(20000)),
            ("/requested_rate/average_kbps", json!(12000)),
            ("/requested_rate/driver_readback", json!(true)),
            ("/live_probe/height", json!(1080)),
            ("/probe_inputs", json!(11)),
            ("/probe_inputs", json!(null)),
            ("/nvenc_cq_probe", json!(null)),
            ("/nvenc_cq_probe/comparison_quality", json!(4)),
            ("/nvenc_cq_probe/requested", json!([101, 15, 100])),
            ("/nvenc_cq_probe/requested", json!([60, 10, 50])),
            ("/nvenc_cq_probe/requested", json!([500, 0, 500])),
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(!session(changed).matches_nvenc_cq(Some(target), &p, 10), "{path}");
        }
    }

    #[test]
    fn tuned_mode_requires_the_live_tuple_and_exact_rate_even_after_cqp_samples_are_released() {
        let mut p = EncodeParams {
            device: "qsv".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30, 1],
            bitrate_kbps: 0,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let mut receipt = json!({
            "job":1,"provider":"qsv","profile":"main10","bit_depth":10,"probe_frames":11, "requested_mode":"lp7-cqp",
            "requested_rate":{"mode":"cqp","average_kbps":0,"peak_kbps":0,"buffer_kbits":0,"hevc_cqp":22,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30,1],"keyint":60,"checked_packets":3}
        });
        let session = |r: &serde_json::Value| Opened {
            bridge: Some(serde_json::from_value(r.clone()).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        let opened = session(&receipt);
        assert!(opened.confirmed_mode("QSV", &p, 10, "lp7-cqp", Some(22)));
        assert!(!opened.confirmed_mode("QSV", &p, 10, "std7-cqp", Some(22)));
        assert!(!opened.confirmed_mode("QSV", &p, 10, "lp7-cqp", Some(23)));
        assert!(!opened.confirmed_mode("QSV", &p, 10, "lp7-cqp", None));
        let mut cloned = receipt.clone();
        cloned["requested_mode"] = json!("clone-lp7-cqp");
        for count in [json!(null), json!(0), json!(2), json!(11)] {
            cloned["probe_inputs"] = count;
            assert!(!session(&cloned).confirmed_mode("QSV", &p, 10, "clone-lp7-cqp", Some(22)));
        }
        cloned["probe_inputs"] = json!(1);
        assert!(session(&cloned).confirmed_mode("QSV", &p, 10, "clone-lp7-cqp", Some(22)));
        cloned["live_probe"]["checked_packets"] = json!(1);
        assert!(!session(&cloned).confirmed_mode("QSV", &p, 10, "clone-lp7-cqp", Some(22)));
        let mut direct = receipt.clone();
        direct["probe_inputs"] = json!(1);
        assert!(!session(&direct).confirmed_mode("QSV", &p, 10, "lp7-cqp", Some(22)));
        for (key, value) in [("requested_mode", json!(null)), ("requested_intel", json!("lp7")), ("probe_frames", json!(12)), ("live_probe", json!(null))] {
            let mut altered = receipt.clone();
            altered[key] = value;
            assert!(!session(&altered).confirmed_mode("QSV", &p, 10, "lp7-cqp", Some(22)));
        }
        p.bitrate_kbps = 4000;
        receipt["requested_mode"] = json!("lp7-vbr");
        receipt["requested_rate"] = json!({"mode":"cbr","average_kbps":4000,"peak_kbps":4000,"buffer_kbits":4000,"driver_readback":false});
        assert!(!session(&receipt).confirmed_mode("QSV", &p, 10, "lp7-vbr", None));
        receipt["requested_rate"] = json!({"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false});
        assert!(session(&receipt).confirmed_mode("QSV", &p, 10, "lp7-vbr", None));
        p.keyint += 1;
        assert!(!session(&receipt).confirmed_mode("QSV", &p, 10, "lp7-vbr", None));
    }

    #[test]
    fn b1_requires_complete_timed_evidence_and_the_exact_vbr_envelope() {
        let params = |api: &str| EncodeParams {
            device: api.to_ascii_lowercase(),
            codec: Codec::H264,
            width: 1280,
            height: 720,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "high".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let receipt = json!({
            "job":1,"provider":"amf","profile":"high","bit_depth":8,"probe_frames":12,"probe_inputs":12,"requested_mode":"b1-speed-vbr",
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"h264","width":1280,"height":720,"rate":[30000,1001],"keyint":60,"checked_packets":4},
            "b1_probe":[[0,-1,"AQ=="],[2,0,"Ag=="],[1,1,"Aw=="],[3,2,"BA=="]]
        });
        let take_as = |value, api: &str, mode: &str| {
            let mut session = Opened {
                bridge: Some(serde_json::from_value(value).ok()?),
                job: 1,
                surface: true,
                codec_config: vec![],
                delay: 8,
                reorder: 1,
                hardware: true,
                vt_quality_permille: None,
            };
            session.take_b1_probe(api, &params(api), 8, mode)
        };
        let take = |value| take_as(value, "AMF", "b1-speed-vbr");
        let mut nvenc = receipt.clone();
        nvenc["provider"] = json!("nvenc");
        assert!(take_as(nvenc.clone(), "NVENC", "b1-speed-vbr").is_none());
        nvenc["requested_mode"] = json!("b1-default-vbr");
        assert!(take_as(nvenc.clone(), "NVENC", "b1-default-vbr").is_some());
        nvenc["b1_probe"][0][1] = json!(0);
        assert!(take_as(nvenc, "NVENC", "b1-default-vbr").is_none());
        assert!(take(receipt.clone()).is_some());
        for (path, bad) in [
            ("/b1_probe", json!(null)),
            ("/b1_probe/0/1", json!(0)),
            ("/b1_probe/1/0", json!(1)),
            ("/b1_probe/2/2", json!("")),
            ("/b1_probe/3/1", json!(3)),
            ("/probe_inputs", json!(1)),
            ("/requested_mode", json!("speed-vbr")),
            ("/requested_rate/peak_kbps", json!(4000)),
            ("/requested_rate/buffer_kbits", json!(4000)),
            ("/requested_rate/driver_readback", json!(true)),
            ("/live_probe/checked_packets", json!(3)),
        ] {
            let mut altered = receipt.clone();
            *altered.pointer_mut(path).unwrap() = bad;
            assert!(take(altered).is_none(), "{path}");
        }
    }

    #[test]
    fn reduced_mf_readback_must_match_the_opt_in_and_the_movie_extent() {
        let params = EncodeParams {
            device: "mf".into(),
            codec: Codec::H264,
            width: 1918,
            height: 1078,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "high".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let mut receipt = json!({
            "job":1,"provider":"mf","profile":"high","bit_depth":8,"probe_frames":11,"d3d11va_verified_frames":3,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"h264","width":1918,"height":1078,"rate":[30000,1001],"keyint":60,"checked_packets":3}
        });
        let session = |r: &serde_json::Value| Opened {
            bridge: Some(serde_json::from_value(r.clone()).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        let mut full = session(&receipt);
        assert!(full.matches_bridge_rate(None, &params, 8));
        assert!(!full.matches_bridge_rate(Some("cbr".as_ref()), &params, 8));
        assert!(full.confirmed_probe("MF", &params, 8).is_some());
        assert!(full.take_mf_b1_probe(&params).is_none());
        let mut paired = receipt.clone();
        paired["mf_b_pts"] = json!(1);
        paired["probe_frames"] = json!(12);
        paired["probe_inputs"] = json!(12);
        paired["live_probe"]["checked_packets"] = json!(4);
        paired["d3d11va_verified_frames"] = json!(4);
        let reordered = |value: &serde_json::Value| Opened { reorder: 1, ..session(value) };
        assert!(reordered(&paired).take_mf_b1_probe(&params).is_none());
        paired["b1_probe"] = json!([[0, -1, "AQ=="], [2, 0, "Ag=="], [1, 1, "Aw=="], [3, 2, "BA=="]]);
        let mut opened = reordered(&paired);
        assert!(opened.take_mf_b1_probe(&params).is_some());
        assert!(opened.b1_requested());
        assert!(opened.take_mf_b1_probe(&params).is_none());
        let mut shifted = paired.clone();
        shifted["b1_probe"][0][1] = json!(0);
        assert!(reordered(&shifted).take_mf_b1_probe(&params).is_none());
        assert!(reordered(&paired).confirmed_probe("MF", &params, 8).is_none());
        for (field, value) in [
            ("mf_b_pts", json!(null)),
            ("mf_b_pts", json!(2)),
            ("d3d11va_verified_frames", json!(3)),
            ("probe_frames", json!(11)),
            ("probe_inputs", json!(null)),
            ("probe_inputs", json!(4)),
        ] {
            let mut bad = paired.clone();
            bad[field] = value;
            assert!(reordered(&bad).take_mf_b1_probe(&params).is_none());
        }
        paired["requested_rate"] = json!({"mode":"cbr","average_kbps":4000,"peak_kbps":4000,"buffer_kbits":4000,"driver_readback":false});
        assert!(reordered(&paired).matches_bridge_rate(Some("cbr".as_ref()), &params, 8));
        assert!(!reordered(&paired).matches_bridge_rate(None, &params, 8));
        assert!(reordered(&paired).take_mf_b1_probe(&params).is_none());
        assert!(session(&receipt).confirmed_compact_mf(&params).is_none());
        receipt["mf_compact"] = json!({"inputs":4,"readback":[480,270]});
        assert!(session(&receipt).confirmed_compact_mf(&params).is_some());
        assert!(session(&receipt).confirmed_held_mf(&params, 40).is_none());
        assert!(!session(&receipt).held_mf_surface());
        let mut held = receipt.clone();
        held["mf_compact"]["hold_frames"] = json!(40);
        assert!(session(&held).confirmed_held_mf(&params, 40).is_some());
        assert!(session(&held).held_mf_surface());
        let planar = Opened { surface: false, ..session(&held) };
        assert!(!planar.held_mf_surface());
        assert!(session(&held).confirmed_held_mf(&params, 39).is_none());
        assert!(session(&held).confirmed_compact_mf(&params).is_none());
        assert!(session(&held).confirmed_probe("MF", &params, 8).is_none());
        held["mf_compact"]["hold_frames"] = json!(null);
        assert!(serde_json::from_value::<super::super::BridgeReceipt>(held).is_err());
        for malformed in [json!([4, [480, 270]]), json!(null)] {
            let mut bad = receipt.clone();
            bad["mf_compact"] = malformed;
            assert!(serde_json::from_value::<super::super::BridgeReceipt>(bad).is_err());
        }
        let mut conflicting = receipt.clone();
        conflicting["probe_inputs"] = json!(1);
        assert!(session(&conflicting).confirmed_compact_mf(&params).is_none());
        assert!(session(&receipt).confirmed_probe("MF", &params, 8).is_none());
        for (field, value) in [("inputs", json!(3)), ("readback", json!([478, 270])), ("readback", json!([1918, 1078]))] {
            let mut stale = receipt.clone();
            stale["mf_compact"][field] = value;
            assert!(session(&stale).confirmed_compact_mf(&params).is_none());
        }
    }

    #[test]
    fn drain_reuse_is_bound_to_the_opened_job_and_live_trial() {
        let mut p = EncodeParams {
            device: "nvenc".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let drain_bytes = u64::from(p.width) * u64::from(p.height) * 3 / 4 * 9;
        let mut receipt = json!({
            "job":17,"provider":"nvenc","profile":"main10","bit_depth":10,"probe_frames":15,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":7},
            "nvenc_trial":{"requested":"control","requested_lookahead":0,"probe_sessions":1,
                "evidence":"control_only","driver_readback":false,"quality_verified":false},
            "flush_reuse_bytes":drain_bytes
        });
        let session = |value| Opened {
            bridge: Some(serde_json::from_value(value).unwrap()),
            job: 17,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        };
        let mut opened = session(receipt.clone());
        let drain = |opened: &Opened, p: &EncodeParams| opened.checked_launch(p, 10, Some("control".as_ref()), None, None)?.flush_reuse_bytes();
        assert_eq!(drain(&opened, &p), Some(drain_bytes));
        assert!(opened.checked_launch(&p, 10, Some("spatial".as_ref()), None, None).is_none());
        p.device = "qsv".into();
        assert!(drain(&opened, &p).is_none());
        p.device = "nvenc".into();
        opened.job += 1;
        assert!(drain(&opened, &p).is_none());
        opened.job -= 1;
        opened.hardware = false;
        assert!(drain(&opened, &p).is_none());

        // No trial requested: absence alone cannot authorize an overlapping drain.
        receipt.as_object_mut().unwrap().remove("nvenc_trial");
        receipt["probe_frames"] = json!(11);
        receipt["live_probe"]["checked_packets"] = json!(3);
        let plain = session(receipt.clone());
        let drain = |opened: &Opened, p: &EncodeParams| opened.checked_launch(p, 10, None, None, None)?.flush_reuse_bytes();
        assert!(drain(&plain, &p).is_some());
        p.rate = [30, 1];
        assert!(drain(&plain, &p).is_none());
        p.rate = [30000, 1001];
        receipt["live_probe"]["checked_packets"] = json!(2);
        assert!(drain(&session(receipt), &p).is_none());
    }

    #[test]
    fn seven_checked_packets_require_matching_nvenc_trial_evidence() {
        let params = EncodeParams {
            device: "nvenc".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let receipt = json!({
            "job":1,"provider":"nvenc","profile":"main10","bit_depth":10,"probe_frames":15,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":7},
            "nvenc_trial":{"requested":"lookahead","requested_lookahead":2,"probe_sessions":8,"observed_future_distance":2,
                "evidence":"repeatable_slice_length_change","driver_readback":false,"quality_verified":false}
        });
        let session = |value, reorder| Opened {
            bridge: Some(serde_json::from_value(value).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder,
            hardware: true,
            vt_quality_permille: None,
        };
        let opened = session(receipt.clone(), 0);
        assert!(opened.matches_nvenc_trial(Some("lookahead".as_ref()), &params, 10));
        assert!(!opened.matches_nvenc_trial(Some("temporal".as_ref()), &params, 10));
        assert!(!opened.matches_nvenc_trial(None, &params, 10));
        for (name, depth, count, evidence) in
            [("lookahead3", 3, 8, "repeatable_slice_length_change"), ("temporal-lookahead", 2, 10, "independent_aq_and_future_slice_changes")]
        {
            let mut value = receipt.clone();
            value["nvenc_trial"]["requested"] = json!(name);
            assert!(!session(value.clone(), 0).matches_nvenc_trial(Some(name.as_ref()), &params, 10));
            value["nvenc_trial"]["requested_lookahead"] = json!(depth);
            value["nvenc_trial"]["observed_future_distance"] = json!(depth);
            value["nvenc_trial"]["probe_sessions"] = json!(count);
            value["nvenc_trial"]["evidence"] = json!(evidence);
            assert!(session(value.clone(), 0).matches_nvenc_trial(Some(name.as_ref()), &params, 10));
            value["nvenc_trial"]["observed_future_distance"] = json!(1);
            assert!(!session(value, 0).matches_nvenc_trial(Some(name.as_ref()), &params, 10));
        }
        let mut ignored = receipt.clone();
        ignored["nvenc_trial"] = json!(null);
        ignored["probe_frames"] = json!(11);
        ignored["live_probe"]["checked_packets"] = json!(3);
        let ordinary = session(ignored, 0);
        assert!(ordinary.matches_nvenc_trial(None, &params, 10));
        assert!(!ordinary.matches_nvenc_trial(Some("lookahead".as_ref()), &params, 10));
        let confirm = |value, reorder| session(value, reorder).confirmed_probe("NVENC", &params, 10);
        assert_eq!(confirm(receipt.clone(), 0), Some(("VBR", 7)));
        assert!(confirm(receipt.clone(), 1).is_none());
        let mut combined = receipt.clone();
        combined["requested_mode"] = json!("lp7-vbr");
        assert!(confirm(combined, 0).is_none());
        let mut contradictory = receipt.clone();
        contradictory["probe_inputs"] = json!(1);
        assert!(confirm(contradictory, 0).is_none());
        for (path, value) in [
            ("/nvenc_trial", json!(null)),
            ("/nvenc_trial/observed_future_distance", json!(1)),
            ("/nvenc_trial/probe_sessions", json!(6)),
            ("/nvenc_trial/requested", json!("spatial")),
            ("/nvenc_trial/driver_readback", json!(true)),
            ("/nvenc_trial/quality_verified", json!(true)),
            ("/nvenc_trial/evidence", json!("control_only")),
            ("/probe_frames", json!(11)),
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(confirm(changed, 0).is_none(), "{path}");
        }
    }

    #[test]
    fn live_probe_binds_main10_and_counts_only_packets_checked_before_open() {
        let mut params = EncodeParams {
            device: "qsv".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let mut receipt = json!({
            "job":1,"provider":"qsv","profile":"main10","bit_depth":10,"probe_frames":12,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":4}
        });
        let mut opened = Opened {
            bridge: Some(serde_json::from_value(receipt.clone()).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 1,
            hardware: true,
            vt_quality_permille: None,
        };
        assert_eq!(opened.confirmed_probe("QSV", &params, 10), Some(("VBR", 4)));
        assert!(opened.confirmed_probe("QSV", &params, 8).is_none());
        assert!(opened.matches_bridge_rate(None, &params, 10));
        assert!(!opened.matches_bridge_rate(Some("cbr".as_ref()), &params, 10));
        let mut tuned = receipt.clone();
        tuned["requested_mode"] = json!("lp7-vbr");
        opened.bridge = Some(serde_json::from_value(tuned).unwrap());
        assert!(opened.confirmed_probe("QSV", &params, 10).is_none());
        for (field, value) in [
            ("codec", json!("h264")),
            ("rate", json!([30, 1])),
            ("width", json!(1920)),
            ("height", json!(1080)),
            ("keyint", json!(30)),
            ("checked_packets", json!(12)),
        ] {
            let mut changed = receipt.clone();
            changed["live_probe"][field] = value;
            opened.bridge = Some(serde_json::from_value(changed).unwrap());
            assert!(opened.confirmed_probe("QSV", &params, 10).is_none(), "{field}");
        }
        opened.bridge = Some(serde_json::from_value(receipt.clone()).unwrap());
        opened.hardware = false;
        assert!(opened.confirmed_probe("QSV", &params, 10).is_none());
        opened.hardware = true;
        params.device = "amf".into();
        assert!(opened.confirmed_probe("QSV", &params, 10).is_none());
        receipt["live_probe"]["kind"] = json!("listing");
        assert!(serde_json::from_value::<super::super::BridgeReceipt>(receipt).is_err());
    }
}
