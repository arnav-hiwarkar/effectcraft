//! Exact VideoToolbox v1 trials. The operator binds a launch plan to one
//! software request. No interpolation across codecs, sizes, cadence or rates.

mod budget;
mod settings;

pub(super) use settings::Settings;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize};

use super::client::EncodeParams;
use super::jobs::Verdict;
use super::wire::{Codec, Colour, ColourRange, Device};

/// Only an exact, identified probe can supply reusable VT evidence. Generic
/// ordinals remain usable for diagnostics, never for installed or pair keys.
pub(super) fn identified(id: &str, codec: Codec, profile: &str, depth: u8) -> bool {
    id.strip_prefix("vt1:").is_some_and(|tag| matches_output(tag, codec, profile, depth))
}

fn matches_output(tag: &str, codec: Codec, profile: &str, depth: u8) -> bool {
    let prefix = match (codec, profile, depth) {
        (Codec::H264, "high", 8) => "h264:high:8:",
        (Codec::Hevc, "main", 8) => "hevc:main:8:",
        (Codec::Hevc, "main10", 10) => "hevc:main10:10:",
        _ => return false,
    };
    tag.strip_prefix(prefix).is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
}

// Optional controls can be absent. Explicit null must not silently turn off a guard.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Operator-only configuration. Each point serializes to one helper argument
/// without the software lookup key or the executable path.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub program: PathBuf,
    pub points: Vec<Point>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    /// A host-side pin for replaying a measured recipe on the same encoder.
    #[serde(default, deserialize_with = "present", skip_serializing)]
    pub calibration_device: Option<String>,
    #[serde(skip_serializing)]
    pub fallback_kbps: u32,
    /// Optional software quality lookup key. Never sent as a VT property.
    #[serde(default, deserialize_with = "present", skip_serializing)]
    pub project_quality: Option<u8>,
    pub codec: Codec,
    profile: String,
    pub bit_depth: u8,
    pub width: u32,
    pub height: u32,
    pub rate: [u32; 2],
    pub keyint: u32,
    bitrate_kbps: u32,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    vt_quality_permille: Option<u16>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    max_kbps: Option<u32>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    match_video_bytes: Option<u64>,
    /// Opt in to the offline average trial. The reference is measured SW video
    /// payload, never the nominal fallback bitrate or whole container length.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    max_frame_qp: Option<u8>,
    /// Require the same offline preferences as the QP trial, without
    /// introducing an average or changing the scalar's size window.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    quality_first: Option<bool>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    lookahead_frames: Option<u8>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    spatial_qp: Option<bool>,
}

impl Point {
    // Unlike the installed pair key, this must survive changes in rate
    // control and duration between the sample and its full validation.
    fn device_tag(&self, device: &Device, generation: &str) -> Option<String> {
        if generation.trim().is_empty()
            || !device.api.eq_ignore_ascii_case("VideoToolbox")
            || device.driver.strip_prefix("macOS ")?.trim().is_empty()
            || !identified(&device.id, self.codec, &self.profile, self.bit_depth)
        {
            return None;
        }
        let mut key = DefaultHasher::new();
        (generation, &device.driver, &device.id).hash(&mut key);
        let (format, _) = device.id.strip_prefix("vt1:")?.rsplit_once(':')?;
        Some(format!("vtcal1:{format}:{:016x}", key.finish()))
    }

    /// Only report this tag after live VT settings and codec validation.
    pub fn calibration_tag(&self, devices: &[Device]) -> Option<String> {
        let [device] = devices else { return None };
        self.device_tag(device, &std::env::var("EFFECTCRAFT_HW_PAIR_GENERATION").ok()?)
    }

    pub fn offline(&self) -> bool {
        self.max_frame_qp.is_some()
    }

    fn validate(&self) -> Result<(), &'static str> {
        let profile = match (self.codec, self.bit_depth) {
            (Codec::H264, 8) => "high",
            (Codec::Hevc, 8) => "main",
            (Codec::Hevc, 10) => "main10",
            _ => return Err("unsupported VT rate v1 depth"),
        };
        if self.profile != profile {
            return Err("VT rate v1 profile and depth disagree");
        }
        if let Some(pin) = &self.calibration_device
            && !pin.strip_prefix("vtcal1:").is_some_and(|s| matches_output(s, self.codec, profile, self.bit_depth))
        {
            return Err("invalid VT calibration device for this output format");
        }
        if [self.width, self.height].into_iter().any(|n| !(64..=8192).contains(&n) || !n.is_multiple_of(2)) {
            return Err("unsupported VT rate v1 geometry");
        }
        if self.rate.contains(&0) || self.rate[0] > i32::MAX as u32 || !(1..=i32::MAX as u32).contains(&self.keyint) {
            return Err("invalid VT rate v1 cadence or key interval");
        }
        if self.fallback_kbps == 0 {
            return Err("VT rate v1 needs a positive fallback bitrate");
        }
        if self.max_kbps.is_some_and(|n| n == 0 || n < self.bitrate_kbps || n > i32::MAX as u32 / 125) {
            return Err("invalid VT rate v1 maximum bitrate");
        }
        match (self.frames, self.match_video_bytes) {
            (None, None) => {}
            (Some(n @ 1..), Some(1..)) if n <= i64::MAX as u64 / u64::from(self.rate[1]) => {}
            _ => return Err("VT rate v1 needs both a valid frame count and positive matched video bytes, or neither"),
        }
        if let Some(q) = self.project_quality
            && (!(1..=100).contains(&q)
                || self.codec != Codec::Hevc
                || self.frames.is_none()
                || self.max_kbps.is_none()
                || (!self.offline() && self.vt_quality_permille.is_none()))
        {
            return Err("HEVC quality translation requires a VT point, peak and matched video budget");
        }
        if let Some(first) = self.quality_first
            && (!first || self.vt_quality_permille.is_none() || self.frames.is_none() || self.max_kbps.is_none())
        {
            return Err("quality_first requires true, VT quality, a peak and matched video bytes");
        }
        if (self.lookahead_frames.is_some() || self.spatial_qp.is_some()) && self.quality_first != Some(true) {
            return Err("VT analysis trials require quality_first");
        }
        // The first live picture is forced out for configuration. Require
        // enough remaining pictures to exercise one whole analysis window.
        if let Some(n) = self.lookahead_frames
            && (!(1..=8).contains(&n) || self.vt_quality_permille == Some(1000) || self.frames.is_none_or(|count| count < u64::from(n) + 2))
        {
            return Err("VT lookahead requires 1..8 frames, quality below 1000 and a complete window after the first IDR");
        }
        if let Some(qp) = self.max_frame_qp {
            if qp > 51 || self.max_kbps.is_none() || self.vt_quality_permille.is_some() || !(1..=i32::MAX as u32 / 1000).contains(&self.bitrate_kbps) {
                return Err("offline VT requires maximum frame QP 0..51, an average and a peak without a quality scalar");
            }
            let (Some(frames), Some(bytes)) = (self.frames, self.match_video_bytes) else {
                return Err("offline VT requires a measured software video size and exact frame count");
            };
            let [num, den] = self.rate.map(u128::from);
            let target = u128::from(self.bitrate_kbps) * 125 * u128::from(frames) * den;
            let reference = u128::from(bytes) * num;
            if target < reference || target * 2 > reference * 3 {
                return Err("offline VT average must target 1.0 to 1.5 times software video bytes");
            }
            return budget::Budget::new(self).validate();
        }
        match (self.bitrate_kbps, self.vt_quality_permille) {
            (0, Some(1..=1000)) => budget::Budget::new(self).validate(),
            (n, None) if n == self.fallback_kbps && n <= i32::MAX as u32 / 1000 => {
                if self.frames.is_some() {
                    budget::Budget::new(self).validate()
                } else {
                    Ok(())
                }
            }
            _ => Err("request the original average or VT quality 1..1000 with zero bitrate"),
        }
    }

    pub fn argument(&self) -> Result<String, String> {
        self.validate()?;
        serde_json::to_string(self).map(|json| format!("--vt-rate-v1={json}")).map_err(|e| e.to_string())
    }

    pub(super) fn params(&self, devices: &[Device]) -> Result<EncodeParams, &'static str> {
        self.validate()?;
        let [device] = devices else { return Err("expected one VT device") };
        if let Some(pin) = &self.calibration_device
            && self.calibration_tag(devices).as_ref() != Some(pin)
        {
            return Err("VT calibration device missing or changed");
        }
        let [caps] = device.encode.as_slice() else { return Err("expected one VT capability") };
        let size = [self.width, self.height];
        if !device.api.eq_ignore_ascii_case("VideoToolbox") || device.id.trim().is_empty() || caps.min_size != size || caps.max_size != size {
            return Err("missing exact VT probe for the requested picture");
        }
        let codec = match self.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        };
        let control = if self.vt_quality_permille.is_some() { "vt_quality_permille" } else { "bitrate" };
        if caps.codec != codec
            || caps.profiles.as_slice() != std::slice::from_ref(&self.profile)
            || caps.bit_depths.as_slice() != [u32::from(self.bit_depth)]
            || !matches!(caps.rate_control.as_slice(), [mode] if mode == control)
        {
            return Err("VT probe must report only the requested codec, profile, depth and rate mode");
        }
        // The ordinary open path also checks codec, profile, depth and rate
        // control together against this one capability.
        Ok(EncodeParams {
            device: device.id.clone(),
            codec: self.codec,
            width: self.width,
            height: self.height,
            rate: self.rate,
            bitrate_kbps: self.bitrate_kbps,
            vt_quality_permille: self.vt_quality_permille,
            profile: self.profile.clone(),
            keyint: self.keyint,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        })
    }

    fn receipt(&self) -> Receipt {
        let prefer_quality = self.offline() || self.quality_first == Some(true);
        Receipt {
            codec: self.codec,
            profile: self.profile.clone(),
            bit_depth: self.bit_depth,
            width: self.width,
            height: self.height,
            rate: self.rate,
            keyint: self.keyint,
            average_bps: (self.bitrate_kbps != 0).then_some(self.bitrate_kbps * 1000),
            vt_quality_permille: self.vt_quality_permille,
            data_rate_limits: self.max_kbps.map(|n| [n * 125, 1]),
            frames: self.frames,
            match_video_bytes: self.match_video_bytes,
            max_frame_qp: self.max_frame_qp,
            real_time: prefer_quality.then_some(false),
            prioritize_speed: prefer_quality.then_some(false),
            lookahead_frames: self.lookahead_frames,
            max_frame_delay_count: self.lookahead_frames,
            spatial_qp: self.spatial_qp,
        }
    }
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    codec: Codec,
    profile: String,
    bit_depth: u8,
    width: u32,
    height: u32,
    rate: [u32; 2],
    keyint: u32,
    #[serde(default, deserialize_with = "present")]
    average_bps: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    vt_quality_permille: Option<u16>,
    #[serde(default, deserialize_with = "present")]
    data_rate_limits: Option<[u32; 2]>,
    #[serde(default, deserialize_with = "present")]
    frames: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    match_video_bytes: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    max_frame_qp: Option<u8>,
    #[serde(default, deserialize_with = "present")]
    real_time: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    prioritize_speed: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    lookahead_frames: Option<u8>,
    #[serde(default, deserialize_with = "present")]
    max_frame_delay_count: Option<u8>,
    #[serde(default, deserialize_with = "present")]
    spatial_qp: Option<bool>,
}

// Serde also accepts positional sequences for a derived struct. The prepared
// plan must be an object with named properties, including the rate units.
fn receipt_object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a named VT receipt object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    d.deserialize_map(Object(std::marker::PhantomData))
}

#[derive(Deserialize)]
struct Prepared {
    #[serde(deserialize_with = "receipt_object")]
    vt_rate_v1: Receipt,
    #[serde(default, deserialize_with = "present")]
    vt_quality_permille: Option<u16>,
    #[serde(default, deserialize_with = "present")]
    vt_quality_f64_bits: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    vt_average_bps: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    hardware: Option<bool>,
}

#[derive(Deserialize)]
struct Delivered {
    vt_frames: u64,
    vt_video_bytes: u64,
}

#[derive(Debug)]
pub(super) enum Rejection {
    Protocol(&'static str),
    Budget(&'static str),
}

impl From<&'static str> for Rejection {
    fn from(why: &'static str) -> Self {
        Self::Protocol(why)
    }
}

/// The client has one active job. Only accepted, copied packet batches enter
/// these counters, including the batch with frame=null during finish.
pub(super) struct Trial {
    expected: Receipt,
    budget: Option<budget::Budget>,
    frames: u64,
    bytes: u64,
}

impl Trial {
    pub(super) fn new(point: &Point) -> Self {
        let guarded = point.vt_quality_permille.is_some() || point.frames.is_some();
        Self { expected: point.receipt(), budget: guarded.then(|| budget::Budget::new(point)), frames: 0, bytes: 0 }
    }

    /// Keep the existing scalar-only exchange sizing policy. Guarded
    /// averages use the normal slots even when the driver misses a peak.
    pub(super) fn packet_limit(&self) -> Option<u64> {
        self.expected.vt_quality_permille?;
        self.budget.as_ref()?.packet_limit()
    }

    pub(super) fn observe(&mut self, verdict: &Verdict, json: &str) -> Result<(), Rejection> {
        match verdict {
            Verdict::Opened { hardware, reorder, delay, .. } => {
                if !*hardware {
                    return Err(Rejection::Protocol("VT hardware unconfirmed"));
                }
                if *reorder != 0 {
                    return Err(Rejection::Protocol("VT calibration requires zero frame reordering"));
                }
                if self.expected.lookahead_frames.is_some_and(|n| u32::from(n) > *delay) {
                    return Err(Rejection::Protocol("VT lookahead exceeds the negotiated queue"));
                }
                self.confirm(json)?;
            }
            Verdict::Packets { packets, .. } => {
                for packet in packets {
                    let index = self.frames;
                    // Reply numbers track submissions. A slot can return
                    // no pictures and the first sample can arrive at drain.
                    // The export layer also verifies the actual IDR bytes.
                    if index == 0 && !packet.key {
                        return Err(Rejection::Protocol("VT first delivered sample is not marked as a key frame"));
                    }
                    self.frames = index.checked_add(1).ok_or("VT frame count overflow")?;
                    self.bytes = self.bytes.checked_add(packet.len).ok_or("VT video byte count overflow")?;
                    if let Some(budget) = &mut self.budget {
                        let time = i128::from(index) * i128::from(self.expected.rate[1]);
                        if i128::from(packet.dts) != time || packet.pts != packet.dts {
                            return Err(Rejection::Protocol("VT sample does not match the calibrated decode timeline"));
                        }
                        budget.observe(packet.len, self.frames, self.bytes).map_err(Rejection::Budget)?;
                    }
                }
            }
            Verdict::Flushed { .. } => {
                let done: Delivered = serde_json::from_str(json).map_err(|_| "missing or invalid VT flush totals")?;
                if (done.vt_frames, done.vt_video_bytes) != (self.frames, self.bytes) {
                    return Err(Rejection::Protocol("VT flush totals differ from delivered video samples"));
                }
                if self.expected.max_frame_qp.is_some() || self.expected.vt_quality_permille.is_some() {
                    self.confirm(json)?;
                }
                if self.expected.max_frame_qp.is_some() {
                    self.confirm_offline_bytes()?;
                } else if let (Some(frames), Some(bytes)) = (self.expected.frames, self.expected.match_video_bytes)
                    && (self.frames != frames || u128::from(self.bytes.abs_diff(bytes)) * 20 > u128::from(bytes))
                {
                    let why = "VT delivered the wrong frame count or missed the video size target by more than 5%";
                    return Err(if self.budget.is_some() { Rejection::Budget(why) } else { Rejection::Protocol(why) });
                }
                log::info!("VT rate v1 validated {} video bytes in {} frames", self.bytes, self.frames);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn budget_message(&self, reason: &str) -> String {
        let mut detail = format!("{reason} after {} video bytes in {} samples", self.bytes, self.frames);
        if let Some(q) = self.expected.vt_quality_permille {
            detail.push_str(&format!(", quality {q}/1000"));
        }
        if let Some(average) = self.expected.average_bps {
            detail.push_str(&format!(", average {average} bits per second"));
        }
        if let Some(qp) = self.expected.max_frame_qp {
            detail.push_str(&format!(", maximum frame QP {qp}"));
        }
        if let (Some(frames), Some(bytes)) = (self.expected.frames, self.expected.match_video_bytes) {
            detail.push_str(&format!(", reference {bytes} bytes in {frames} frames"));
        }
        if let Some([limit, _]) = self.expected.data_rate_limits {
            detail.push_str(&format!(", peak {limit} bytes per second"));
        }
        detail
    }

    fn confirm(&self, json: &str) -> Result<(), &'static str> {
        let prepared: Prepared = serde_json::from_str(json).map_err(|_| "missing or invalid VT rate v1 receipt")?;
        if prepared.vt_rate_v1 != self.expected || prepared.vt_quality_permille != self.expected.vt_quality_permille {
            return Err("VT rate v1 receipt differs from request");
        }
        if let Some(q) = self.expected.vt_quality_permille {
            let expected = f64::from(q) / 1000.0;
            let bits = prepared.vt_quality_f64_bits.ok_or("missing VT quality readback")?;
            if prepared.hardware != Some(true)
                || prepared.vt_average_bps != Some(0)
                || (bits != expected.to_bits() && bits != f64::from(expected as f32).to_bits())
            {
                return Err("VT hardware, scalar quality or inactive average unconfirmed");
            }
            log::info!("VT quality {q}/1000 read back as {}, average inactive", f64::from_bits(bits));
        } else if prepared.vt_quality_f64_bits.is_some() || prepared.vt_average_bps.is_some() {
            return Err("unexpected VT quality readback for average mode");
        }
        Ok(())
    }

    fn confirm_offline_bytes(&self) -> Result<(), &'static str> {
        let (Some(frames), Some(reference), Some(bps)) = (self.expected.frames, self.expected.match_video_bytes, self.expected.average_bps) else {
            return Err("incomplete offline VT budget");
        };
        let [num, den] = self.expected.rate.map(u128::from);
        let delivered = u128::from(self.bytes);
        let reference = u128::from(reference);
        if self.frames != frames || delivered < reference || delivered * 2 > reference * 3 {
            return Err("offline VT missed frame count or the 1.0 to 1.5 times software video byte range");
        }
        // Compare in bits scaled by the timebase numerator. Never round the
        // expected payload or apply tolerance to the hard software limits.
        let target = u128::from(bps) * u128::from(frames) * den;
        if (delivered * 8 * num).abs_diff(target) * 20 > target {
            return Err("offline VT missed its requested average bitrate by more than 5%");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::jobs::Packet;
    use serde_json::{Value, json};

    fn average() -> Value {
        json!({
            "codec": "hevc", "profile": "main", "bit_depth": 8, "width": 3840, "height": 2160,
            "rate": [30000, 1001], "keyint": 60, "fallback_kbps": 15001, "bitrate_kbps": 15001,
            "max_kbps": 20000, "frames": 2, "match_video_bytes": 1000
        })
    }

    fn point(value: Value) -> Point {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn launch_excludes_software_key_and_refuses_conflicting_or_unrepresentable_intent() {
        let argument = point(average()).argument().unwrap();
        let sent: Value = serde_json::from_str(argument.strip_prefix("--vt-rate-v1=").unwrap()).unwrap();
        assert!(sent.get("fallback_kbps").is_none());
        assert_eq!(sent["max_kbps"], average()["max_kbps"]);
        for (k, v) in [
            ("vt_quality_permille", json!(825)),
            ("bit_depth", json!(10)),
            ("profile", json!("main10")),
            ("bitrate_kbps", json!(14999)),
            ("max_kbps", json!(15000)),
            ("max_kbps", json!(u32::MAX)),
            ("rate", json!([30000, 0])),
            ("frames", json!(u64::MAX)),
            ("match_video_bytes", json!(0)),
        ] {
            let mut bad = average();
            bad[k] = v;
            assert!(point(bad).argument().is_err(), "{k}");
        }
        let mut partial = average();
        partial.as_object_mut().unwrap().remove("frames");
        assert!(point(partial).argument().is_err());
        let mut null_limit = average();
        null_limit["max_kbps"] = Value::Null;
        assert!(serde_json::from_value::<Point>(null_limit).is_err());
    }

    fn opened(quality: Option<u16>) -> Verdict {
        Verdict::Opened { job: 1, codec_config: String::new(), delay: 1, reorder: 0, hardware: true, vt_quality_permille: quality }
    }

    #[test]
    fn calibration_identity_is_specific_to_the_output_format() {
        let id = "vt1:hevc:main10:10:0123456789abcdef";
        assert!(identified(id, Codec::Hevc, "main10", 10));
        assert!(!identified(id, Codec::H264, "high", 8));
        assert!(!identified(id, Codec::Hevc, "main", 8));
        assert!(!identified(id, Codec::Hevc, "main10", 8));
        for stale in ["videotoolbox:0", "vt1:hevc:main10:10:", "vt1:hevc:main10:10:0123456789abcdeg"] {
            assert!(!identified(stale, Codec::Hevc, "main10", 10));
        }
    }

    #[test]
    fn a_replayed_point_requires_the_same_machine_driver_encoder_and_format() {
        let mut plan = point(average());
        let mut device: Device = serde_json::from_value(json!({
            "api":"VideoToolbox", "id":"vt1:hevc:main:8:0123456789abcdef", "name":"trial", "driver":"macOS 15.0",
            "encode":[{"codec":"hevc", "profiles":["main"], "bit_depths":[8],
                "min_size":[3840,2160], "max_size":[3840,2160], "rate_control":["bitrate"]}]
        }))
        .unwrap();
        let tag = plan.device_tag(&device, "first").unwrap();
        plan.calibration_device = Some(tag.clone());
        assert!(!plan.argument().unwrap().contains(&tag));
        plan.frames = Some(3);
        assert_eq!(plan.device_tag(&device, "first").as_ref(), Some(&tag));
        plan.frames = Some(2);
        assert_eq!(plan.device_tag(&device, " "), None);
        assert_ne!(plan.device_tag(&device, "second").as_ref(), Some(&tag));
        device.driver = "macOS 15.1".into();
        assert_ne!(plan.device_tag(&device, "first").as_ref(), Some(&tag));
        device.driver = "macOS 15.0".into();
        device.id = "vt1:hevc:main:8:0123456789abcdee".into();
        assert_ne!(plan.device_tag(&device, "first").as_ref(), Some(&tag));
        device.id = "videotoolbox:0".into();
        assert!(plan.params(&[device]).is_err());
        plan.calibration_device = Some(tag.replace("hevc:main:8", "hevc:main10:10"));
        assert!(plan.argument().is_err());
    }

    #[test]
    fn ambiguous_or_legacy_probes_do_not_qualify_as_exact() {
        let point = point(average());
        let mut device: Device = serde_json::from_value(json!({
            "api":"VideoToolbox", "id":"vt:0", "name":"trial", "driver":"test",
            "encode":[{"codec":"hevc", "profiles":["main"], "bit_depths":[8],
                "min_size":[3840,2160], "max_size":[3840,2160], "rate_control":["bitrate"]}]
        }))
        .unwrap();
        assert!(point.params(std::slice::from_ref(&device)).is_ok());
        assert!(point.params(&[device.clone(), device.clone()]).is_err());
        let mut mixed = device.clone();
        mixed.encode[0].profiles.push("main10".into());
        mixed.encode[0].bit_depths.push(10);
        assert!(point.params(&[mixed]).is_err());
        device.encode[0].min_size = [64, 64];
        assert!(point.params(&[device]).is_err());
    }

    #[test]
    fn even_an_unguarded_average_requires_named_properties_and_final_totals() {
        let mut plan = average();
        for key in ["max_kbps", "frames", "match_video_bytes"] {
            plan.as_object_mut().unwrap().remove(key);
        }
        let mut trial = Trial::new(&point(plan));
        let positional = json!({"vt_rate_v1":["hevc","main",8,3840,2160,[30000,1001],60,15001000]});
        assert!(trial.observe(&opened(None), &positional.to_string()).is_err());
        assert!(trial.observe(&Verdict::Flushed { job: 1 }, "{}").is_err());
        assert!(trial.observe(&Verdict::Flushed { job: 1 }, r#"{"vt_frames":0,"vt_video_bytes":1}"#).is_err());
    }

    #[test]
    fn prepared_average_is_in_bits_and_maximum_in_bytes_for_one_second() {
        let mut trial = Trial::new(&point(average()));
        let mut prepared = json!({"vt_rate_v1": {
            "codec":"hevc", "profile":"main", "bit_depth":8, "width":3840, "height":2160,
            "rate":[30000,1001], "keyint":60, "average_bps":15001000, "data_rate_limits":[2500000,1],
            "frames":2, "match_video_bytes":1000
        }});
        let accept = |trial: &mut Trial, reply: &Value| trial.observe(&opened(None), &reply.to_string());
        assert!(accept(&mut trial, &prepared).is_ok());
        for (k, v) in [
            ("codec", json!("h264")),
            ("rate", json!([30, 1])),
            ("bit_depth", json!(10)),
            ("keyint", json!(61)),
            ("average_bps", json!(15001)),
            ("data_rate_limits", json!([2500000, 2])),
            ("frames", json!(3)),
            ("vt_quality_permille", json!(825)),
            ("other", json!(1)),
        ] {
            let mut changed = prepared.clone();
            changed["vt_rate_v1"][k] = v;
            assert!(accept(&mut trial, &changed).is_err(), "{k}");
        }
        prepared["vt_rate_v1"].as_object_mut().unwrap().remove("data_rate_limits");
        assert!(accept(&mut trial, &prepared).is_err());
        assert!(accept(&mut trial, &json!({})).is_err());
    }

    #[test]
    fn uncapped_quality_requires_both_echoes_and_no_average() {
        let mut plan = json!({
            "codec":"h264", "profile":"high", "bit_depth":8, "width":1920, "height":1080,
            "rate":[24,1], "keyint":48, "vt_quality_permille":825
        });
        let mut reply = json!({"vt_rate_v1":plan, "vt_quality_permille":825, "vt_quality_f64_bits":0.825_f64.to_bits(), "vt_average_bps":0, "hardware":true});
        plan["fallback_kbps"] = json!(12000);
        plan["bitrate_kbps"] = json!(0);
        let mut trial = Trial::new(&point(plan));
        let mut accept = |v: &Value| trial.observe(&opened(Some(825)), &v.to_string());
        assert!(accept(&reply).is_ok());
        reply["vt_rate_v1"]["average_bps"] = json!(12000000);
        assert!(accept(&reply).is_err());
        reply["vt_rate_v1"].as_object_mut().unwrap().remove("average_bps");
        reply.as_object_mut().unwrap().remove("vt_quality_permille");
        assert!(accept(&reply).is_err());
    }

    #[test]
    fn analysis_trial_needs_queue_room_and_matching_hints() {
        let mut plan = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[30000,1001], "keyint":60, "vt_quality_permille":825, "frames":6, "match_video_bytes":300000,
            "lookahead_frames":4, "spatial_qp":true
        });
        let mut reply = json!({"vt_rate_v1":plan, "vt_quality_permille":825, "hardware":true,
            "vt_quality_f64_bits":0.825_f64.to_bits(), "vt_average_bps":0});
        reply["vt_rate_v1"]["data_rate_limits"] = json!([2_500_000, 1]);
        reply["vt_rate_v1"]["real_time"] = json!(false);
        reply["vt_rate_v1"]["prioritize_speed"] = json!(false);
        reply["vt_rate_v1"]["max_frame_delay_count"] = json!(4);
        plan["max_kbps"] = json!(20000);
        plan["fallback_kbps"] = json!(15000);
        plan["bitrate_kbps"] = json!(0);
        assert!(point(plan.clone()).argument().is_err());
        plan["quality_first"] = json!(true);
        for (key, bad) in [("vt_quality_permille", 1000), ("frames", 5), ("lookahead_frames", 0), ("lookahead_frames", 9)] {
            let mut invalid = plan.clone();
            invalid[key] = json!(bad);
            assert!(point(invalid).argument().is_err());
        }
        let p = point(plan);
        p.argument().unwrap();
        let mut trial = Trial::new(&p);
        let mut start = opened(Some(825));
        assert!(trial.observe(&start, &reply.to_string()).is_err());
        if let Verdict::Opened { delay, .. } = &mut start {
            *delay = 4;
        }
        trial.observe(&start, &reply.to_string()).unwrap();
        for (key, bad) in [("spatial_qp", json!(false)), ("lookahead_frames", json!(2)), ("max_frame_delay_count", json!(3))] {
            let mut changed = reply.clone();
            changed["vt_rate_v1"][key] = bad;
            assert!(trial.observe(&start, &changed.to_string()).is_err());
        }
    }

    #[test]
    fn scalar_quality_preference_needs_offline_readback_at_open_and_flush() {
        let mut plan = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[30000,1001], "keyint":60, "vt_quality_permille":825, "frames":1, "match_video_bytes":1000
        });
        let mut reply = json!({"vt_rate_v1":plan, "vt_quality_permille":825, "hardware":true,
            "vt_quality_f64_bits":0.825_f64.to_bits(), "vt_average_bps":0, "vt_frames":1, "vt_video_bytes":1000});
        reply["vt_rate_v1"]["data_rate_limits"] = json!([2_500_000, 1]);
        plan["max_kbps"] = json!(20000);
        plan["fallback_kbps"] = json!(15000);
        plan["bitrate_kbps"] = json!(0);
        plan["quality_first"] = json!(true);
        let p = point(plan);
        p.argument().unwrap();
        let mut trial = Trial::new(&p);
        assert!(trial.observe(&opened(Some(825)), &reply.to_string()).is_err());
        reply["vt_rate_v1"]["real_time"] = json!(false);
        reply["vt_rate_v1"]["prioritize_speed"] = json!(false);
        trial.observe(&opened(Some(825)), &reply.to_string()).unwrap();
        let packets = vec![Packet { offset: 0, len: 1000, pts: 0, dts: 0, key: true }];
        trial.observe(&Verdict::Packets { job: 1, frame: None, slot: None, packets }, "").unwrap();
        let flushed = Verdict::Flushed { job: 1 };
        for field in ["real_time", "prioritize_speed"] {
            let mut changed = reply.clone();
            changed["vt_rate_v1"][field] = json!(true);
            assert!(trial.observe(&flushed, &changed.to_string()).is_err());
        }
        trial.observe(&flushed, &reply.to_string()).unwrap();
    }

    #[test]
    fn matching_payload_cannot_mask_changed_quality_after_drain() {
        let mut plan = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[30000,1001], "keyint":60, "vt_quality_permille":825, "frames":1, "match_video_bytes":1000
        });
        let mut reply = json!({"vt_rate_v1":plan, "vt_quality_permille":825, "hardware":true,
            "vt_quality_f64_bits":f64::from(0.825_f32).to_bits(), "vt_average_bps":0});
        reply["vt_rate_v1"]["data_rate_limits"] = json!([2_500_000, 1]);
        plan["max_kbps"] = json!(20000);
        plan["fallback_kbps"] = json!(15000);
        plan["bitrate_kbps"] = json!(0);
        plan["project_quality"] = json!(70);
        let p = point(plan);
        p.argument().unwrap();
        let run = |start: &Value, end: &Value, len: u64| {
            let mut trial = Trial::new(&p);
            trial.observe(&opened(Some(825)), &start.to_string())?;
            let packets = vec![Packet { offset: 0, len, pts: 0, dts: 0, key: true }];
            trial.observe(&Verdict::Packets { job: 1, frame: None, slot: None, packets }, "")?;
            let mut done = end.clone();
            done["vt_frames"] = json!(1);
            done["vt_video_bytes"] = json!(len);
            trial.observe(&Verdict::Flushed { job: 1 }, &done.to_string())
        };
        assert!(run(&reply, &reply, 1000).is_ok());
        assert!(run(&reply, &reply, 1051).is_err());
        assert!(run(&reply, &json!({}), 1000).is_err());
        for (key, bad) in [
            ("vt_quality_f64_bits", json!(0.82501_f64.to_bits())),
            ("vt_average_bps", json!(15000000)),
            ("hardware", json!(false)),
            ("vt_quality_permille", json!(826)),
            ("vt_rate_v1", json!({})),
        ] {
            let mut changed = reply.clone();
            changed[key] = bad;
            assert!(run(&changed, &reply, 1000).is_err(), "{key}");
            assert!(run(&reply, &changed, 1000).is_err(), "{key}");
            changed.as_object_mut().unwrap().remove(key);
            assert!(run(&reply, &changed, 1000).is_err(), "{key}");
        }
    }

    #[test]
    fn offline_average_is_bounded_by_measured_payload_not_fallback_kbps() {
        let mut row = average();
        row["frames"] = json!(60);
        row["project_quality"] = json!(75);
        row["match_video_bytes"] = json!(3_003_000);
        row["max_frame_qp"] = json!(28);
        for kbps in [11999, 12000, 17000, 18000, 18001] {
            row["bitrate_kbps"] = json!(kbps);
            assert_eq!(point(row.clone()).argument().is_ok(), (12000..=18000).contains(&kbps));
        }
        row["bitrate_kbps"] = json!(17000);
        for (key, value) in [
            ("project_quality", json!(0)),
            ("vt_quality_permille", json!(750)),
            ("max_frame_qp", json!(52)),
            ("max_kbps", json!(16000)),
            ("frames", json!(u64::MAX)),
        ] {
            let mut bad = row.clone();
            bad[key] = value;
            assert!(point(bad).argument().is_err(), "{key}");
        }
        row["max_frame_qp"] = Value::Null;
        assert!(serde_json::from_value::<Point>(row).is_err());
    }

    #[test]
    fn offline_readback_and_actual_bytes_are_required_through_drain() {
        let row = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[25,1], "keyint":50, "fallback_kbps":15000, "project_quality":70,
            "bitrate_kbps":18000, "max_kbps":54000, "frames":2, "match_video_bytes":120000, "max_frame_qp":24
        });
        let p = point(row);
        p.argument().unwrap();
        let receipt = json!({
            "codec":"hevc", "profile":"main10", "bit_depth":10, "width":3840, "height":2160,
            "rate":[25,1], "keyint":50, "average_bps":18000000, "data_rate_limits":[6750000,1],
            "frames":2, "match_video_bytes":120000, "max_frame_qp":24, "real_time":false, "prioritize_speed":false
        });
        let run = |prepared: &Value, final_plan: &Value, total: u64| {
            let mut trial = Trial::new(&p);
            trial.observe(&opened(None), &json!({"vt_rate_v1":prepared}).to_string())?;
            for (frame, len, time) in [(Some(0), 1000, 0), (None, total - 1000, 1)] {
                let packets = vec![Packet { offset: 0, len, pts: time, dts: time, key: time == 0 }];
                trial.observe(&Verdict::Packets { job: 1, frame, slot: frame.map(|_| 0), packets }, "")?;
            }
            let done = json!({"vt_frames":2, "vt_video_bytes":total, "vt_rate_v1":final_plan});
            trial.observe(&Verdict::Flushed { job: 1 }, &done.to_string())
        };
        for total in [170999, 171000, 180000, 180001] {
            assert_eq!(run(&receipt, &receipt, total).is_ok(), (171000..=180000).contains(&total));
        }
        for (key, value) in [("max_frame_qp", json!(25)), ("real_time", json!(true)), ("prioritize_speed", json!(true))] {
            let mut changed = receipt.clone();
            changed[key] = value;
            assert!(run(&changed, &receipt, 180000).is_err());
            assert!(run(&receipt, &changed, 180000).is_err());
            changed.as_object_mut().unwrap().remove(key);
            assert!(run(&receipt, &changed, 180000).is_err());
        }
        assert!(run(&receipt, &Value::Null, 180000).is_err());
    }

    #[test]
    fn delayed_payload_counts_once_and_the_host_enforces_the_guard_even_if_the_helper_does_not() {
        let deliver = |bytes: u64, receipt: Value| {
            let mut trial = Trial::new(&point(average()));
            for (frame, len) in [(Some(0), 20), (Some(1), 0), (None, bytes - 20)] {
                let time = if frame.is_none() { 1001 } else { 0 };
                let packets = if len == 0 { vec![] } else { vec![Packet { offset: 9, len, pts: time, dts: time, key: time == 0 }] };
                trial.observe(&Verdict::Packets { job: 1, frame, slot: frame.map(|_| 0), packets }, "")?;
            }
            trial.observe(&Verdict::Flushed { job: 1 }, &receipt.to_string())
        };
        for bytes in [949_u64, 950, 1050, 1051] {
            let receipt = json!({"vt_frames":2,"vt_video_bytes":bytes});
            assert_eq!(deliver(bytes, receipt).is_ok(), (950..=1050).contains(&bytes));
        }
        for wrong in [json!({}), json!({"vt_frames":2}), json!({"vt_frames":1,"vt_video_bytes":1000}), json!({"vt_frames":2,"vt_video_bytes":999})] {
            assert!(deliver(1000, wrong).is_err());
        }
    }
}
