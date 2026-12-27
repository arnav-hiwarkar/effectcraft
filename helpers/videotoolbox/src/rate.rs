//! The launch plan is operator policy. No quality conversion from fallback kbps,
//! no extrapolation between codecs or picture formats, no automatic retries.
use serde_json::{Value, json};

pub const MAX_SIDE: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtCodec {
    H264,
    Hevc,
    HevcMain10,
}

impl VtCodec {
    pub const ALL: [Self; 3] = [Self::H264, Self::Hevc, Self::HevcMain10];

    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::H264 => ("h264", "high"),
            Self::Hevc => ("hevc", "main"),
            Self::HevcMain10 => ("hevc", "main10"),
        }
    }

    pub fn depth(self) -> u8 {
        match self {
            Self::H264 | Self::Hevc => 8,
            Self::HevcMain10 => 10,
        }
    }

    /// Compare the hardware's HEVCDecoderConfigurationRecord with the offer.
    /// The host separately parses the SPS before accepting the stream.
    pub fn validate_hvcc(self, data: &[u8]) -> Result<(), String> {
        let profile = match self {
            Self::Hevc => 1,
            Self::HevcMain10 => 2,
            Self::H264 => return Err("unexpected HEVC configuration for H.264".into()),
        };
        // Ignore the tier flag, but require profile space zero, 4:2:0,
        // both component depths and four-byte lengths.
        if data.len() < 23
            || data[0] != 1
            || data[1] & 0xdf != profile
            || data[16] & 3 != 1
            || data[17] & 7 != self.depth() - 8
            || data[18] & 7 != self.depth() - 8
            || data[21] & 3 != 3
            || data[22] < 3
        {
            return Err(format!("VideoToolbox hvcC does not confirm HEVC {} 4:2:0 at {} bits", self.names().1, self.depth()));
        }
        let mut rest = &data[23..];
        let mut present = [false; 3];
        for _ in 0..data[22] {
            let (&[header, hi, lo], after) = rest.split_first_chunk::<3>().ok_or("truncated hvcC array")?;
            rest = after;
            let kind = header & 63;
            for _ in 0..u16::from_be_bytes([hi, lo]) {
                let (size, after) = rest.split_first_chunk::<2>().ok_or("missing hvcC NAL length")?;
                let (nal, after) = after.split_at_checked(usize::from(u16::from_be_bytes(*size))).ok_or("truncated hvcC NAL")?;
                if nal.len() < 3 || (nal[0] >> 1) & 63 != kind {
                    return Err("invalid hvcC NAL header".into());
                }
                if (32..=34).contains(&kind) {
                    present[usize::from(kind - 32)] = true;
                }
                rest = after;
            }
        }
        if !rest.is_empty() || present.contains(&false) {
            return Err("unexpected hvcC tail or missing VPS, SPS or PPS".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    AverageBps(i32),
    QualityPermille(u16),
}

impl Target {
    pub fn mode(self) -> &'static str {
        match self {
            Self::AverageBps(_) => "bitrate",
            Self::QualityPermille(_) => "vt_quality_permille",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VtConfig {
    pub codec: VtCodec,
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    pub frame_duration: u32,
    pub keyframe_interval: u32,
    pub target: Target,
    /// DataRateLimits is expressed in bytes over one second, even for fractional fps.
    pub max_bytes: Option<i32>,
    /// Launch-only. Requires offline quality preference and measured software bytes.
    pub max_frame_qp: Option<u8>,
    pub quality_first: bool,
    pub lookahead_frames: Option<u8>,
    pub spatial_qp: Option<bool>,
}

fn positive(v: &Value, field: &str) -> Result<u32, String> {
    v[field].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0).ok_or_else(|| format!("expected a positive 32-bit integer for {field}"))
}

fn quality(n: u64) -> Result<u16, String> {
    u16::try_from(n).ok().filter(|q| (1..=1000).contains(q)).ok_or_else(|| "expected VT quality 1..1000".into())
}

impl VtConfig {
    fn read(r: &Value) -> Result<Self, String> {
        // Only the original 8-bit open messages can omit bit_depth.
        let depth = r.get("bit_depth").map_or(Some(8), Value::as_u64);
        let codec = VtCodec::ALL
            .into_iter()
            .find(|c| {
                let (name, profile) = c.names();
                r["codec"] == name && r["profile"] == profile && depth == Some(u64::from(c.depth()))
            })
            .ok_or("expected 8-bit H.264 High, 8-bit HEVC Main or 10-bit HEVC Main10")?;
        let (width, height) = (positive(r, "width")?, positive(r, "height")?);
        if [width, height].into_iter().any(|n| !(64..=MAX_SIDE).contains(&n) || !n.is_multiple_of(2)) {
            return Err(format!("unsupported 4:2:0 size {width}x{height}"));
        }
        let rate = r["rate"].as_array().filter(|a| a.len() == 2).ok_or("expected rate [num, den]")?;
        let part = |i: usize| rate[i].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0).ok_or("invalid frame rate");
        let (timescale, frame_duration) = (part(0)?, part(1)?);
        let keyframe_interval = positive(r, "keyint")?;
        if timescale > i32::MAX as u32 || keyframe_interval > i32::MAX as u32 {
            return Err("frame timescale or key interval is too large".into());
        }
        let target = match (r["bitrate_kbps"].as_u64(), r.get("vt_quality_permille")) {
            (Some(0), Some(q)) => Target::QualityPermille(quality(q.as_u64().ok_or("invalid VT quality")?)?),
            (Some(kbps @ 1..), None) => {
                let bps = kbps.checked_mul(1000).and_then(|n| i32::try_from(n).ok()).ok_or("average bitrate is too large")?;
                Target::AverageBps(bps)
            }
            _ => return Err("choose a positive average or VT quality with zero bitrate".into()),
        };
        Ok(Self {
            codec,
            width,
            height,
            timescale,
            frame_duration,
            keyframe_interval,
            target,
            max_bytes: None,
            max_frame_qp: None,
            quality_first: false,
            lookahead_frames: None,
            spatial_qp: None,
        })
    }

    pub fn prefer_quality(self) -> bool {
        self.max_frame_qp.is_some() || self.quality_first
    }

    pub fn fps(self) -> f64 {
        f64::from(self.timescale) / f64::from(self.frame_duration)
    }

    pub fn receipt(self) -> Value {
        let (codec, profile) = self.codec.names();
        let mut plan = json!({
            "codec": codec, "profile": profile, "bit_depth": self.codec.depth(), "width": self.width, "height": self.height,
            "rate": [self.timescale, self.frame_duration], "keyint": self.keyframe_interval,
        });
        match self.target {
            Target::AverageBps(bps) => plan["average_bps"] = json!(bps),
            Target::QualityPermille(q) => plan["vt_quality_permille"] = json!(q),
        }
        if let Some(bytes) = self.max_bytes {
            plan["data_rate_limits"] = json!([bytes, 1]);
        }
        if let Some(qp) = self.max_frame_qp {
            plan["max_frame_qp"] = json!(qp);
        }
        if self.prefer_quality() {
            plan["real_time"] = json!(false);
            plan["prioritize_speed"] = json!(false);
        }
        if let Some(n) = self.lookahead_frames {
            plan["lookahead_frames"] = json!(n);
            plan["max_frame_delay_count"] = json!(n);
        }
        if let Some(allow) = self.spatial_qp {
            plan["spatial_qp"] = json!(allow);
        }
        plan
    }
}

/// Only the requested double or its exact single-precision representation is accepted.
pub fn confirmed(actual: Option<f64>, expected: f64) -> bool {
    let Some(actual) = actual else { return false };
    expected.is_finite() && actual.is_finite() && (actual == expected || actual == f64::from(expected as f32))
}

/// Keep the observed precision across JSON. A rounded permille echo alone
/// cannot distinguish a nearby driver setting or an active average target.
pub fn quality_bits(q: u16, actual: Option<f64>, average: Option<f64>) -> Result<u64, String> {
    if average != Some(0.0) {
        return Err(format!("VT quality requires an inactive average bitrate (read back {average:?})"));
    }
    actual
        .filter(|&n| confirmed(Some(n), f64::from(q) / 1000.0))
        .map(f64::to_bits)
        .ok_or_else(|| format!("VT quality {q}/1000 unconfirmed (read back {actual:?})"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    Legacy(Option<u16>),
    Exact(VtConfig, Option<Match>),
}

impl Launch {
    pub fn parse(arg: &str) -> Result<Self, String> {
        if let Some(q) = arg.strip_prefix("--vt-quality-permille=") {
            return Ok(Self::Legacy(Some(quality(q.parse().map_err(|_| "invalid VT quality")?)?)));
        }
        let raw = arg.strip_prefix("--vt-rate-v1=").ok_or("unknown VT helper argument")?;
        let plan: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        for key in plan.as_object().ok_or("expected a VT rate object")?.keys() {
            if !matches!(
                key.as_str(),
                "codec"
                    | "profile"
                    | "bit_depth"
                    | "width"
                    | "height"
                    | "rate"
                    | "keyint"
                    | "bitrate_kbps"
                    | "vt_quality_permille"
                    | "max_kbps"
                    | "frames"
                    | "match_video_bytes"
                    | "max_frame_qp"
                    | "quality_first"
                    | "lookahead_frames"
                    | "spatial_qp"
            ) {
                return Err(format!("unknown VT rate field {key}"));
            }
        }
        if plan.get("bit_depth").is_none() {
            return Err("explicit bit_depth required".into());
        }
        let mut config = VtConfig::read(&plan)?;
        if plan.get("max_kbps").is_some() {
            let kbps = positive(&plan, "max_kbps")?;
            let bytes = i32::try_from(u64::from(kbps) * 125).map_err(|_| "maximum bitrate is too large")?;
            if matches!(config.target, Target::AverageBps(bps) if bps / 8 > bytes) {
                return Err("maximum is below the average bitrate".into());
            }
            config.max_bytes = Some(bytes);
        }
        if let Some(qp) = plan.get("max_frame_qp") {
            let qp = qp.as_u64().filter(|&q| q <= 51).ok_or("expected maximum frame QP 0..51")?;
            config.max_frame_qp = Some(qp as u8);
        }
        let guard = match (plan.get("frames"), plan.get("match_video_bytes")) {
            (None, None) if config.max_frame_qp.is_some() => return Err("offline QP requires measured software video bytes".into()),
            (None, None) => None,
            (Some(n), Some(b)) => {
                let frames = n.as_u64().filter(|&n| n > 0 && n <= i64::MAX as u64 / u64::from(config.frame_duration)).ok_or("invalid frame count")?;
                let bytes = b.as_u64().filter(|&b| b > 0).ok_or("invalid matched video size")?;
                Some(Match::new(config, frames, bytes)?)
            }
            _ => return Err("provide both frames and match_video_bytes".into()),
        };
        if let Some(first) = plan.get("quality_first") {
            if first.as_bool() != Some(true) || !matches!(config.target, Target::QualityPermille(_)) || guard.is_none() || config.max_bytes.is_none() {
                return Err("quality_first requires true, scalar quality, measured bytes and a peak".into());
            }
            config.quality_first = true;
        }
        if let Some(value) = plan.get("lookahead_frames") {
            let n = value.as_u64().filter(|n| (1..=8).contains(n)).ok_or("expected a lookahead of 1..8 frames")?;
            if !config.quality_first || config.target == Target::QualityPermille(1000) || guard.is_none_or(|g| g.frames < n + 2) {
                return Err("lookahead requires offline scalar quality below 1000 and a complete window after the first IDR".into());
            }
            config.lookahead_frames = Some(n as u8);
        }
        if let Some(value) = plan.get("spatial_qp") {
            if !config.quality_first {
                return Err("spatial QP requires offline scalar quality".into());
            }
            config.spatial_qp = Some(value.as_bool().ok_or("expected a boolean for spatial QP")?);
        }
        Ok(Self::Exact(config, guard))
    }

    pub fn exact_quality(self) -> Option<u16> {
        match self {
            Self::Exact(VtConfig { target: Target::QualityPermille(q), .. }, _) => Some(q),
            _ => None,
        }
    }

    /// Profile names are unique among the three supported configurations.
    /// An exact launch already binds the codec and ignores inherited hints.
    pub fn probes(self, profile: Option<&str>) -> impl Iterator<Item = VtConfig> {
        let selected = match self {
            Self::Exact(config, _) => Some(config.codec),
            Self::Legacy(_) => VtCodec::ALL.into_iter().find(|codec| Some(codec.names().1) == profile),
        };
        VtCodec::ALL.into_iter().filter(move |&codec| selected.is_none_or(|wanted| wanted == codec)).filter_map(move |codec| self.probe(codec))
    }

    pub fn probe(self, codec: VtCodec) -> Option<VtConfig> {
        match self {
            Self::Exact(c, _) => (c.codec == codec).then_some(c),
            Self::Legacy(q) => {
                let target = q.map_or(Target::AverageBps(10_000_000), Target::QualityPermille);
                Some(VtConfig {
                    codec,
                    width: 1920,
                    height: 1080,
                    timescale: 30,
                    frame_duration: 1,
                    keyframe_interval: 60,
                    target,
                    max_bytes: legacy_limit(target),
                    max_frame_qp: None,
                    quality_first: false,
                    lookahead_frames: None,
                    spatial_qp: None,
                })
            }
        }
    }

    pub fn open(self, r: &Value) -> Result<(VtConfig, Option<Match>), String> {
        // Maximum and matching are launch-only. Never ignore a misplaced option.
        for key in r.as_object().ok_or("expected an open request")?.keys() {
            if !matches!(
                key.as_str(),
                "op" | "job"
                    | "device"
                    | "codec"
                    | "profile"
                    | "bit_depth"
                    | "width"
                    | "height"
                    | "rate"
                    | "keyint"
                    | "bitrate_kbps"
                    | "vt_quality_permille"
                    | "colour"
                    | "slots"
            ) {
                return Err(format!("unsupported encode.open field {key}"));
            }
        }
        let mut c = VtConfig::read(r)?;
        match self {
            Self::Exact(expected, guard) => {
                c.max_bytes = expected.max_bytes;
                c.max_frame_qp = expected.max_frame_qp;
                c.quality_first = expected.quality_first;
                c.lookahead_frames = expected.lookahead_frames;
                c.spatial_qp = expected.spatial_qp;
                if c != expected {
                    return Err("open request differs from the exact VT launch plan".into());
                }
                Ok((c, guard))
            }
            Self::Legacy(quality) => {
                let point = match c.target {
                    Target::QualityPermille(q) => Some(q),
                    Target::AverageBps(_) => None,
                };
                if point != quality {
                    return Err("rate control differs from the probed mode or quality".into());
                }
                c.max_bytes = legacy_limit(c.target);
                Ok((c, None))
            }
        }
    }
}

fn legacy_limit(target: Target) -> Option<i32> {
    match target {
        // Keep the original integer rounding for odd kbps.
        Target::AverageBps(bps) => Some(bps / 16 * 3),
        Target::QualityPermille(_) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub frames: u64,
    pub bytes: u64,
    // Inclusive payload interval after intersecting rate tolerance and hard size limits.
    bounds: [u128; 2],
}

impl Match {
    fn new(config: VtConfig, frames: u64, bytes: u64) -> Result<Self, String> {
        let reference = u128::from(bytes);
        let bounds = if config.max_frame_qp.is_some() {
            let (Target::AverageBps(bps), Some(_)) = (config.target, config.max_bytes) else {
                return Err("offline QP requires an average bitrate and a one-second peak".into());
            };
            // Video bytes = bits/s * frames * duration / (8 * timescale).
            // Compare before rounding, including for short clips at fractional fps.
            let scale = u128::from(config.timescale);
            let target = (bps as u128 / 8) * u128::from(frames) * u128::from(config.frame_duration);
            if target < reference * scale || target * 2 > reference * scale * 3 {
                return Err("offline average must target 1.0 to 1.5 times software video bytes".into());
            }
            let lo = (target * 19).div_ceil(scale * 20).max(reference);
            let hi = (target * 21 / (scale * 20)).min(reference * 3 / 2);
            if lo > hi || lo > u128::from(u64::MAX) {
                return Err("no representable offline video payload".into());
            }
            [lo, hi]
        } else {
            [(reference * 19).div_ceil(20), reference * 21 / 20]
        };
        Ok(Self { frames, bytes, bounds })
    }

    pub fn validate(self, frames: u64, bytes: u64) -> Result<(), String> {
        let [lo, hi] = self.bounds;
        if frames != self.frames || !(lo..=hi).contains(&u128::from(bytes)) {
            return Err(format!("VT delivered {bytes} video bytes in {frames} frames, expected {lo}..={hi} in {} frames", self.frames));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({
            "codec": "hevc", "profile": "main", "width": 3840, "height": 2160,
            "bit_depth": 8, "rate": [30000, 1001], "keyint": 60, "bitrate_kbps": 15001
        })
    }

    fn exact(plan: &Value) -> Result<Launch, String> {
        Launch::parse(&format!("--vt-rate-v1={plan}"))
    }

    #[test]
    fn scoped_discovery_preserves_the_selected_probe_and_exact_plan() {
        let legacy = Launch::Legacy(Some(825));
        let full: Vec<_> = legacy.probes(None).collect();
        assert_eq!(full.len(), VtCodec::ALL.len());
        for config in full {
            let selected = legacy.probes(Some(config.codec.names().1));
            assert!(selected.eq([config]));
            assert!(Launch::Exact(config, None).probes(Some("high")).eq([config]));
        }
    }

    #[test]
    fn exact_average_drops_only_the_unrequested_limit_and_binds_the_probe() {
        let mut open = request();
        let mode = exact(&open).unwrap();
        let probe = mode.probe(VtCodec::Hevc).unwrap();
        assert!(mode.probe(VtCodec::H264).is_none());
        assert_eq!(probe.target.mode(), "bitrate");
        assert_eq!(probe.receipt()["average_bps"], open["bitrate_kbps"].as_u64().unwrap() * 1000);
        assert!(probe.max_bytes.is_none());
        open.as_object_mut().unwrap().remove("bit_depth");
        assert_eq!(mode.open(&open).unwrap().0, probe);
        let old = Launch::Legacy(None).open(&open).unwrap().0;
        assert_eq!(old.target, probe.target);
        assert!(old.max_bytes.is_some());
        for (key, changed) in [
            ("bit_depth", json!(10)),
            ("width", json!(1920)),
            ("height", json!(1080)),
            ("rate", json!([30, 1])),
            ("keyint", json!(120)),
            ("bitrate_kbps", json!(15000)),
        ] {
            let mut other = open.clone();
            other[key] = changed;
            assert!(mode.open(&other).is_err(), "{key}");
        }
        open["codec"] = json!("h264");
        open["profile"] = json!("high");
        assert!(mode.open(&open).is_err());
    }

    #[test]
    fn hevc_record_must_match_both_depths_profile_and_nal_layout() {
        let mut record = vec![0u8; 23];
        record[0] = 1;
        record[1] = 2;
        record[16..19].copy_from_slice(&[0xfd, 0xfa, 0xfa]);
        record[21] = 3;
        record[22] = 3;
        for kind in 32u8..=34 {
            record.extend([kind, 0, 1, 0, 3, kind << 1, 1, 0x80]);
        }
        let codec = VtCodec::HevcMain10;
        assert!(codec.validate_hvcc(&record).is_ok());
        assert!(VtCodec::Hevc.validate_hvcc(&record).is_err());
        for (index, value) in [(1, 1), (16, 0xfe), (17, 0xf8), (18, 0xf8), (21, 1), (23, 33)] {
            let mut bad = record.clone();
            bad[index] = value;
            assert!(codec.validate_hvcc(&bad).is_err());
        }
        for end in 0..record.len() {
            assert!(codec.validate_hvcc(&record[..end]).is_err());
        }
        record[1] = 1;
        record[17..19].fill(0xf8);
        assert!(VtCodec::Hevc.validate_hvcc(&record).is_ok());
    }

    #[test]
    fn main10_is_a_distinct_probe_and_requires_explicit_depth_on_open() {
        let mut open = request();
        open["profile"] = json!("main10");
        open["bit_depth"] = json!(10);
        for quality in [false, true] {
            if quality {
                open["bitrate_kbps"] = json!(0);
                open["vt_quality_permille"] = json!(850);
            }
            let mut plan = open.clone();
            plan["max_kbps"] = json!(24000);
            let mode = exact(&plan).unwrap();
            let probe = mode.probe(VtCodec::HevcMain10).unwrap();
            assert!(mode.probe(VtCodec::Hevc).is_none());
            assert!(mode.probe(VtCodec::H264).is_none());
            assert_eq!(mode.open(&open).unwrap().0, probe);
            let receipt = probe.receipt();
            assert_eq!(receipt["profile"], open["profile"]);
            assert_eq!(receipt["bit_depth"], open["bit_depth"]);
            assert_eq!(receipt["data_rate_limits"], json!([24000 * 125, 1]));
            assert!(mode.open(&request()).is_err());
            let mut missing = open.clone();
            missing.as_object_mut().unwrap().remove("bit_depth");
            assert!(mode.open(&missing).is_err());
            assert!(exact(&missing).is_err());
        }
        for (codec, profile, depth) in [("h264", "high", 10), ("h264", "main10", 10), ("hevc", "main", 10), ("hevc", "main10", 8), ("hevc", "main10", 12)] {
            let mut bad = request();
            bad["codec"] = json!(codec);
            bad["profile"] = json!(profile);
            bad["bit_depth"] = json!(depth);
            assert!(exact(&bad).is_err());
            assert!(Launch::Legacy(None).open(&bad).is_err());
        }
    }

    #[test]
    fn analysis_preferences_are_bound_to_the_trial_and_live_session() {
        let mut open = request();
        open["bitrate_kbps"] = json!(0);
        open["vt_quality_permille"] = json!(825);
        let mut plan = open.clone();
        plan["frames"] = json!(60);
        plan["match_video_bytes"] = json!(3_003_000);
        plan["max_kbps"] = json!(20000);
        plan["lookahead_frames"] = json!(4);
        assert!(exact(&plan).is_err());
        plan["quality_first"] = json!(true);
        for allow in [true, false] {
            plan["spatial_qp"] = json!(allow);
            let launch = exact(&plan).unwrap();
            let live = launch.open(&open).unwrap().0;
            assert_eq!(launch.probe(live.codec), Some(live));
            assert_eq!(live.receipt()["spatial_qp"], allow);
            assert_eq!(live.receipt()["max_frame_delay_count"], plan["lookahead_frames"]);
            assert_eq!(live.receipt()["lookahead_frames"], plan["lookahead_frames"]);
            assert!(live.receipt().get("average_bps").is_none());
        }
        for (key, value) in [("vt_quality_permille", json!(1000)), ("lookahead_frames", json!(9)), ("frames", json!(5)), ("spatial_qp", Value::Null)] {
            let mut invalid = plan.clone();
            invalid[key] = value;
            assert!(exact(&invalid).is_err());
        }
    }

    #[test]
    fn quality_never_inherits_an_average_or_an_unrequested_maximum() {
        let mut open = request();
        open["codec"] = json!("h264");
        open["profile"] = json!("high");
        open["bitrate_kbps"] = json!(0);
        open["vt_quality_permille"] = json!(825);
        let legacy = Launch::parse("--vt-quality-permille=825").unwrap();
        let (uncapped, _) = legacy.open(&open).unwrap();
        assert!(uncapped.max_bytes.is_none());
        assert_eq!(uncapped, exact(&open).unwrap().open(&open).unwrap().0);
        let mut plan = open.clone();
        plan["max_kbps"] = json!(20001);
        let capped = exact(&plan).unwrap();
        assert_eq!(capped.exact_quality().map(u64::from), open["vt_quality_permille"].as_u64());
        assert!(legacy.exact_quality().is_none());
        let (c, _) = capped.open(&open).unwrap();
        assert_eq!(uncapped.target, c.target);
        assert_eq!(c.receipt()["data_rate_limits"], json!([20001 * 1000 / 8, 1]));
        assert!(c.receipt().get("average_bps").is_none());
        assert!(capped.open(&plan).is_err());
        plan["quality_first"] = json!(true);
        assert!(exact(&plan).is_err());
        plan["frames"] = json!(60);
        plan["match_video_bytes"] = json!(3_003_000);
        let preferred = exact(&plan).unwrap();
        let (live, _) = preferred.open(&open).unwrap();
        assert_eq!(preferred.probe(live.codec), Some(live));
        assert_eq!(live.target, uncapped.target);
        assert!(live.receipt().get("average_bps").is_none());
        for key in ["real_time", "prioritize_speed"] {
            assert_eq!(live.receipt()[key], false);
            assert!(uncapped.receipt().get(key).is_none());
        }
        open["vt_quality_permille"] = json!(826);
        assert!(legacy.open(&open).is_err());
        assert!(capped.open(&open).is_err());
        open["bitrate_kbps"] = json!(1000);
        assert!(exact(&open).is_err());
    }

    #[test]
    fn impossible_and_unrepresentable_settings_are_refused() {
        for (key, value) in [
            ("max_kbps", json!(15000)),
            ("max_kbps", json!(u32::MAX)),
            ("bitrate_kbps", json!(u64::MAX)),
            ("rate", json!([30, 0])),
            ("keyint", json!(u32::MAX)),
            ("bit_depth", json!(10)),
            ("profile", json!("main10")),
            ("width", json!(1919)),
            ("match_video_bytes", json!(500)),
        ] {
            let mut plan = request();
            plan[key] = value;
            assert!(exact(&plan).is_err(), "{key}");
        }
    }

    #[test]
    fn exact_scalar_readback_allows_only_the_float_round_trip() {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!confirmed(Some(invalid), invalid));
            assert!(!confirmed(Some(invalid), f64::MAX.copysign(invalid)));
        }
        for point in [0.001, 0.825, request_fps()] {
            assert!(confirmed(Some(point), point));
            assert!(confirmed(Some(f64::from(point as f32)), point));
            assert!(!confirmed(Some(point + 1e-8), point));
            assert!(!confirmed(Some(point - 0.001), point));
            assert!(!confirmed(None, point));
        }
    }

    #[test]
    fn quality_evidence_preserves_precision_and_requires_an_inactive_average() {
        for actual in [0.825, f64::from(0.825_f32)] {
            assert_eq!(quality_bits(825, Some(actual), Some(0.0)), Ok(actual.to_bits()));
            for average in [None, Some(1.0), Some(f64::NAN)] {
                assert!(quality_bits(825, Some(actual), average).is_err());
            }
        }
        for actual in [None, Some(0.82501), Some(f64::NAN)] {
            assert!(quality_bits(825, actual, Some(0.0)).is_err());
        }
    }

    fn request_fps() -> f64 {
        VtConfig::read(&request()).unwrap().fps()
    }

    #[test]
    fn offline_launch_binds_the_probe_and_rejects_unfunded_or_unbounded_points() {
        let open = request();
        let mut plan = open.clone();
        plan["frames"] = json!(60);
        plan["match_video_bytes"] = json!(3_003_000);
        plan["max_kbps"] = json!(45000);
        plan["max_frame_qp"] = json!(24);
        let launch = exact(&plan).unwrap();
        let probe = launch.probe(VtCodec::Hevc).unwrap();
        assert_eq!(launch.open(&open).unwrap().0, probe);
        assert_eq!(probe.receipt()["max_frame_qp"], plan["max_frame_qp"]);
        assert!(launch.open(&plan).is_err());
        for (key, value) in [("max_frame_qp", json!(52)), ("max_frame_qp", Value::Null), ("bitrate_kbps", json!(11999)), ("bitrate_kbps", json!(18001))] {
            let mut bad = plan.clone();
            bad[key] = value;
            assert!(exact(&bad).is_err(), "{key}");
        }
        for key in ["frames", "match_video_bytes", "max_kbps"] {
            let mut bad = plan.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(exact(&bad).is_err());
        }
        plan["bitrate_kbps"] = json!(0);
        plan["vt_quality_permille"] = json!(800);
        assert!(exact(&plan).is_err());
    }

    #[test]
    fn fractional_cadence_keeps_the_hard_limits_even_with_rate_tolerance() {
        for (kbps, low, high) in [(12000, 3_003_000, 3_153_150), (15000, 3_566_063, 3_941_437), (18000, 4_279_275, 4_504_500)] {
            let mut open = request();
            open["bitrate_kbps"] = json!(kbps);
            let mut plan = open.clone();
            plan["frames"] = json!(60);
            plan["match_video_bytes"] = json!(3_003_000);
            plan["max_kbps"] = json!(45000);
            plan["max_frame_qp"] = json!(24);
            let guard = exact(&plan).unwrap().open(&open).unwrap().1.unwrap();
            assert!(guard.validate(60, low - 1).is_err());
            assert!(guard.validate(60, low).is_ok());
            assert!(guard.validate(60, high).is_ok());
            assert!(guard.validate(60, high + 1).is_err());
            assert!(guard.validate(59, high).is_err());
        }
    }

    #[test]
    fn match_requires_complete_video_and_both_size_bounds() {
        let mut plan = request();
        plan["frames"] = json!(120);
        plan["match_video_bytes"] = json!(10000);
        let (_, guard) = exact(&plan).unwrap().open(&request()).unwrap();
        let guard = guard.unwrap();
        assert!(guard.validate(119, 10000).is_err());
        assert!(guard.validate(120, 9499).is_err());
        assert!(guard.validate(120, 9500).is_ok());
        assert!(guard.validate(120, 10500).is_ok());
        assert!(guard.validate(120, 10501).is_err());
        assert!(guard.validate(120, u64::MAX).is_err());
    }
}
