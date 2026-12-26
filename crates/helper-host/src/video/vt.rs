//! Exact VideoToolbox v1 trials. The operator binds a launch plan to one
//! software request. No interpolation across codecs, sizes, cadence or rates.

use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize};

use super::client::EncodeParams;
use super::jobs::Verdict;
use super::wire::{Codec, Colour, ColourRange, Device};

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
}

impl Point {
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
        if [self.width, self.height].into_iter().any(|n| !(64..=8192).contains(&n) || !n.is_multiple_of(2)) {
            return Err("unsupported VT rate v1 geometry");
        }
        if self.rate.contains(&0) || self.rate[0] > i32::MAX as u32 || !(1..=i32::MAX as u32).contains(&self.keyint) {
            return Err("invalid VT rate v1 cadence or key interval");
        }
        if self.fallback_kbps == 0 {
            return Err("VT rate v1 needs a positive fallback bitrate");
        }
        match (self.bitrate_kbps, self.vt_quality_permille) {
            (0, Some(1..=1000)) => {}
            (n, None) if n == self.fallback_kbps && n <= i32::MAX as u32 / 1000 => {}
            _ => return Err("request the original average or VT quality 1..1000 with zero bitrate"),
        }
        if self.max_kbps.is_some_and(|n| n == 0 || n < self.bitrate_kbps || n > i32::MAX as u32 / 125) {
            return Err("invalid VT rate v1 maximum bitrate");
        }
        if let Some(q) = self.project_quality
            && (!(1..=100).contains(&q) || self.codec != Codec::Hevc || self.frames.is_none() || self.max_kbps.is_none() || self.vt_quality_permille.is_none())
        {
            return Err("HEVC quality translation requires a VT point, peak and matched video budget");
        }
        match (self.frames, self.match_video_bytes) {
            (None, None) => Ok(()),
            (Some(n @ 1..), Some(1..)) if n <= i64::MAX as u64 / u64::from(self.rate[1]) => Ok(()),
            _ => Err("VT rate v1 needs both a valid frame count and positive matched video bytes, or neither"),
        }
    }

    pub fn argument(&self) -> Result<String, String> {
        self.validate()?;
        serde_json::to_string(self).map(|json| format!("--vt-rate-v1={json}")).map_err(|e| e.to_string())
    }

    pub(super) fn params(&self, devices: &[Device]) -> Result<EncodeParams, &'static str> {
        self.validate()?;
        let [device] = devices else { return Err("expected one VT device") };
        let [caps] = device.encode.as_slice() else { return Err("expected one VT capability") };
        let size = [self.width, self.height];
        if !device.api.eq_ignore_ascii_case("VideoToolbox") || device.id.trim().is_empty() || caps.min_size != size || caps.max_size != size {
            return Err("missing exact VT probe for the requested picture");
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
}

// Serde also accepts positional sequences for a derived struct. The prepared
// plan must be an object with named properties, including the rate units.
fn receipt_object<'de, D: Deserializer<'de>>(d: D) -> Result<Receipt, D::Error> {
    struct Object;

    impl<'de> serde::de::Visitor<'de> for Object {
        type Value = Receipt;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a VT rate v1 object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Receipt, A::Error> {
            Receipt::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    d.deserialize_map(Object)
}

#[derive(Deserialize)]
struct Prepared {
    #[serde(deserialize_with = "receipt_object")]
    vt_rate_v1: Receipt,
    #[serde(default, deserialize_with = "present")]
    vt_quality_permille: Option<u16>,
}

#[derive(Deserialize)]
struct Delivered {
    vt_frames: u64,
    vt_video_bytes: u64,
}

/// The client has one active job. Only accepted, copied packet batches enter
/// these counters, including the batch with frame=null during finish.
pub(super) struct Trial {
    expected: Receipt,
    frames: u64,
    bytes: u64,
}

impl Trial {
    pub(super) fn new(point: &Point) -> Self {
        Self { expected: point.receipt(), frames: 0, bytes: 0 }
    }

    pub(super) fn observe(&mut self, verdict: &Verdict, json: &str) -> Result<(), &'static str> {
        match verdict {
            Verdict::Opened { hardware, .. } => {
                let prepared: Prepared = serde_json::from_str(json).map_err(|_| "missing or invalid VT rate v1 receipt")?;
                if !*hardware || prepared.vt_rate_v1 != self.expected || prepared.vt_quality_permille != self.expected.vt_quality_permille {
                    return Err("VT hardware or prepared rate v1 receipt differs from request");
                }
            }
            Verdict::Packets { packets, .. } => {
                self.frames = self.frames.checked_add(packets.len() as u64).ok_or("VT frame count overflow")?;
                for packet in packets {
                    self.bytes = self.bytes.checked_add(packet.len).ok_or("VT video byte count overflow")?;
                }
            }
            Verdict::Flushed { .. } => {
                let done: Delivered = serde_json::from_str(json).map_err(|_| "missing or invalid VT flush totals")?;
                if (done.vt_frames, done.vt_video_bytes) != (self.frames, self.bytes) {
                    return Err("VT flush totals differ from delivered video samples");
                }
                if let (Some(frames), Some(bytes)) = (self.expected.frames, self.expected.match_video_bytes)
                    && (self.frames != frames || u128::from(self.bytes.abs_diff(bytes)) * 20 > u128::from(bytes))
                {
                    return Err("VT delivered the wrong frame count or missed the video size target by more than 5%");
                }
                log::info!("VT rate v1 validated {} video bytes in {} frames", self.bytes, self.frames);
            }
            _ => {}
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
    fn ambiguous_or_legacy_probes_do_not_qualify_as_exact() {
        let point = point(average());
        let mut device: Device = serde_json::from_value(json!({
            "api":"VideoToolbox", "id":"vt:0", "name":"trial", "driver":"test",
            "encode":[{"codec":"hevc", "profiles":["main"], "bit_depths":[8],
                "min_size":[3840,2160], "max_size":[3840,2160], "rate_control":["bitrate"]}]
        })).unwrap();
        assert!(point.params(std::slice::from_ref(&device)).is_ok());
        assert!(point.params(&[device.clone(), device.clone()]).is_err());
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
        let mut reply = json!({"vt_rate_v1":plan, "vt_quality_permille":825});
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
    fn delayed_payload_counts_once_and_the_host_enforces_the_guard_even_if_the_helper_does_not() {
        let deliver = |bytes: u64, receipt: Value| {
            let mut trial = Trial::new(&point(average()));
            for (frame, len) in [(Some(0), 20), (Some(1), 0), (None, bytes - 20)] {
                let packets = if len == 0 { vec![] } else { vec![Packet { offset: 9, len, pts: 0, dts: 0, key: true }] };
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
