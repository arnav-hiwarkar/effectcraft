//! Bind the bridge's live forced-IDR trial to the accepted open. An installed
//! encoder can report which route it ran, but cannot attest physical execution.

use super::{Codec, EncodeParams, Opened, PictureLayout};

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
            _ => return false,
        };
        expected == (self.requested_lookahead, self.probe_sessions, self.evidence.as_str(), self.observed_future_distance)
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

// Never downgrade a malformed extension to a legacy reply. Check the raw
// receipt first with typed deserialization so duplicate fields also fail.
pub(super) fn claims_bridge(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).is_ok_and(|v| {
        [
            "requested_rate",
            "probe_frames",
            "probe_inputs",
            "live_probe",
            "requested_mode",
            "nvenc_trial",
            "d3d11va_verified_frames",
            "mf_compact",
            "requested_vaapi",
        ]
        .iter()
        .any(|key| v.get(key).is_some())
    })
}

impl Opened {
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
            _ => None,
        }
    }

    /// Return the requested rate mode and number of validated probe packets.
    /// The v1 bridge buffers exactly its delay beyond the second IDR. One
    /// reordered picture needs a fourth packet to exercise the B picture too.
    pub fn confirmed_probe(&self, api: &str, p: &EncodeParams, depth: u8) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        // Compact and cloned probes have separate input contracts.
        if bridge.mf_compact.is_some() || bridge.probe_inputs.is_some_and(|n| n != bridge.probe_frames) {
            return None;
        }
        let mode = bridge.confirmed_request(api, &p.profile, depth, p.bitrate_kbps)?;
        Some((mode, self.live_packets(api, p)?))
    }

    /// A single probe input and one movie input are separate contracts.
    /// Bind the movie tail to the requested duration before submitting pixels.
    pub fn confirmed_held_vaapi(&self, p: &EncodeParams, depth: u8, frames: u64) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        if !(2..=600).contains(&frames)
            || bridge.vaapi_hold() != Some(frames)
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
        if compact.hold_frames != frames || bridge.probe_inputs.is_some_and(|n| n != compact.inputs) {
            return None;
        }
        let mode = bridge.confirmed_request("mf", &p.profile, 8, p.bitrate_kbps)?;
        let checked = self.live_packets("mf", p)?;
        let expected = [p.width, p.height].map(|n| n.div_ceil(8) * 2);
        (compact.inputs == checked + 1 && self.delay == 8 && compact.readback == expected).then_some((mode, checked))
    }

    /// Validate the operator selection after open. For CQP the caller must
    /// also use open_cqp_encoder_bounded to verify the three actual samples.
    pub fn confirmed_mode(&self, api: &str, p: &EncodeParams, depth: u8, mode: &str, qp: Option<u8>) -> bool {
        let Some(bridge) = &self.bridge else { return false };
        if self.reorder != 0 || self.live_packets(api, p) != Some(3) || bridge.requested_intel.is_some() || bridge.requested_mode.as_deref() != Some(mode) {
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

    fn live_packets(&self, api: &str, p: &EncodeParams) -> Option<u32> {
        let bridge = self.bridge.as_ref()?;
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
            || (mf && (self.reorder != 0 || bridge.bit_depth != 8 || bridge.requested_intel.is_some() || bridge.requested_mode.is_some()))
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
            "provider":"vaapi","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,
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
            "provider":"vaapi","profile":"main10","bit_depth":10,"probe_frames":11,"probe_inputs":1,"requested_mode":mode,
            "requested_rate":{"mode":"cqp","average_kbps":0,"peak_kbps":0,"buffer_kbits":0,"hevc_cqp":22,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30,1],"keyint":60,"checked_packets":3},
            "requested_vaapi":{"async_depth":2,"extra_hw_frames":4,"extra_visible_bytes":4*bytes,"surface":"p010le","driver_readback":false}
        });
        let accepts = |r| {
            let Ok(bridge) = serde_json::from_value(r) else { return false };
            let opened = Opened {
                bridge: Some(bridge),
                job: 1,
                surface: true,
                codec_config: vec![],
                delay: 8,
                reorder: 0,
                hardware: true,
                vt_quality_permille: None,
            };
            opened.confirmed_mode("VAAPI", &p, 10, mode, Some(22))
        };
        assert!(accepts(receipt.clone()));
        for (key, value) in [
            ("probe_inputs", json!(11)),
            ("requested_mode", json!("surface-std4-cqp")),
            ("requested_vaapi", json!([2, 4, 4*bytes, "p010le", false])),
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
            "provider":"qsv","profile":"main10","bit_depth":10,"probe_frames":11, "requested_mode":"lp7-cqp",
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
            "provider":"mf","profile":"high","bit_depth":8,"probe_frames":11,"d3d11va_verified_frames":3,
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
        assert!(session(&receipt).confirmed_compact_mf(&params).is_none());
        receipt["mf_compact"] = json!({"inputs":4,"readback":[480,270]});
        assert!(session(&receipt).confirmed_compact_mf(&params).is_some());
        assert!(session(&receipt).confirmed_held_mf(&params, 40).is_none());
        let mut held = receipt.clone();
        held["mf_compact"]["hold_frames"] = json!(40);
        assert!(session(&held).confirmed_held_mf(&params, 40).is_some());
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
            "provider":"nvenc","profile":"main10","bit_depth":10,"probe_frames":15,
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
            "provider":"qsv","profile":"main10","bit_depth":10,"probe_frames":12,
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
