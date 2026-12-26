//! The launch plan is operator policy. No quality conversion from fallback kbps,
//! no extrapolation between codecs or picture formats, no automatic retries.
use serde_json::{Value, json};

pub const MAX_SIDE: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtCodec {
    H264,
    Hevc,
}

impl VtCodec {
    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::H264 => ("h264", "high"),
            Self::Hevc => ("hevc", "main"),
        }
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
}

fn positive(v: &Value, field: &str) -> Result<u32, String> {
    v[field].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0)
        .ok_or_else(|| format!("expected a positive 32-bit integer for {field}"))
}

fn quality(n: u64) -> Result<u16, String> {
    u16::try_from(n).ok().filter(|q| (1..=1000).contains(q)).ok_or_else(|| "expected VT quality 1..1000".into())
}

impl VtConfig {
    fn read(r: &Value) -> Result<Self, String> {
        // Protocol v1 omits depth and always transports 8-bit planar 4:2:0.
        if r.get("bit_depth").is_some_and(|d| d.as_u64() != Some(8)) {
            return Err("only 8-bit input is supported".into());
        }
        let codec = [VtCodec::H264, VtCodec::Hevc].into_iter().find(|c| {
            let (name, profile) = c.names();
            r["codec"] == name && r["profile"] == profile
        }).ok_or("expected H.264 High or HEVC Main (8-bit)")?;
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
        Ok(Self { codec, width, height, timescale, frame_duration, keyframe_interval, target, max_bytes: None })
    }

    pub fn fps(self) -> f64 {
        f64::from(self.timescale) / f64::from(self.frame_duration)
    }

    pub fn receipt(self) -> Value {
        let (codec, profile) = self.codec.names();
        let mut plan = json!({
            "codec": codec, "profile": profile, "bit_depth": 8, "width": self.width, "height": self.height,
            "rate": [self.timescale, self.frame_duration], "keyint": self.keyframe_interval,
        });
        match self.target {
            Target::AverageBps(bps) => plan["average_bps"] = json!(bps),
            Target::QualityPermille(q) => plan["vt_quality_permille"] = json!(q),
        }
        if let Some(bytes) = self.max_bytes {
            plan["data_rate_limits"] = json!([bytes, 1]);
        }
        plan
    }
}

/// Only the requested double or its exact single-precision representation is accepted.
pub fn confirmed(actual: Option<f64>, expected: f64) -> bool {
    actual == Some(expected) || actual == Some(f64::from(expected as f32))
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
            if !matches!(key.as_str(), "codec" | "profile" | "bit_depth" | "width" | "height" | "rate" | "keyint"
                | "bitrate_kbps" | "vt_quality_permille" | "max_kbps" | "frames" | "match_video_bytes") {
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
        let guard = match (plan.get("frames"), plan.get("match_video_bytes")) {
            (None, None) => None,
            (Some(n), Some(b)) => {
                let frames = n.as_u64().filter(|&n| n > 0 && n <= i64::MAX as u64 / u64::from(config.frame_duration))
                    .ok_or("invalid frame count")?;
                let bytes = b.as_u64().filter(|&b| b > 0).ok_or("invalid matched video size")?;
                Some(Match { frames, bytes })
            }
            _ => return Err("provide both frames and match_video_bytes".into()),
        };
        Ok(Self::Exact(config, guard))
    }

    pub fn probe(self, codec: VtCodec) -> Option<VtConfig> {
        match self {
            Self::Exact(c, _) => (c.codec == codec).then_some(c),
            Self::Legacy(q) => {
                let target = q.map_or(Target::AverageBps(10_000_000), Target::QualityPermille);
                Some(VtConfig { codec, width: 1920, height: 1080, timescale: 30, frame_duration: 1,
                    keyframe_interval: 60, target, max_bytes: legacy_limit(target) })
            }
        }
    }

    pub fn open(self, r: &Value) -> Result<(VtConfig, Option<Match>), String> {
        // Maximum and matching are launch-only. Never ignore a misplaced option.
        for key in r.as_object().ok_or("expected an open request")?.keys() {
            if !matches!(key.as_str(), "op" | "job" | "device" | "codec" | "profile" | "bit_depth" | "width" | "height"
                | "rate" | "keyint" | "bitrate_kbps" | "vt_quality_permille" | "colour" | "slots") {
                return Err(format!("unsupported encode.open field {key}"));
            }
        }
        let mut c = VtConfig::read(r)?;
        match self {
            Self::Exact(expected, guard) => {
                c.max_bytes = expected.max_bytes;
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
}

impl Match {
    pub fn validate(self, frames: u64, bytes: u64) -> Result<(), String> {
        if frames != self.frames || u128::from(bytes.abs_diff(self.bytes)) * 20 > u128::from(self.bytes) {
            return Err(format!("VT delivered {bytes} video bytes in {frames} frames, expected {} ±5% in {} frames", self.bytes, self.frames));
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
            ("bit_depth", json!(10)), ("width", json!(1920)), ("height", json!(1080)),
            ("rate", json!([30, 1])), ("keyint", json!(120)), ("bitrate_kbps", json!(15000)),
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
        let (c, _) = capped.open(&open).unwrap();
        assert_eq!(uncapped.target, c.target);
        assert_eq!(c.receipt()["data_rate_limits"], json!([20001 * 1000 / 8, 1]));
        assert!(c.receipt().get("average_bps").is_none());
        assert!(capped.open(&plan).is_err());
        open["vt_quality_permille"] = json!(826);
        assert!(legacy.open(&open).is_err());
        assert!(capped.open(&open).is_err());
        open["bitrate_kbps"] = json!(1000);
        assert!(exact(&open).is_err());
    }

    #[test]
    fn impossible_and_unrepresentable_settings_are_refused() {
        for (key, value) in [
            ("max_kbps", json!(15000)), ("max_kbps", json!(u32::MAX)), ("bitrate_kbps", json!(u64::MAX)),
            ("rate", json!([30, 0])), ("keyint", json!(u32::MAX)), ("bit_depth", json!(10)),
            ("profile", json!("main10")), ("width", json!(1919)), ("match_video_bytes", json!(500)),
        ] {
            let mut plan = request();
            plan[key] = value;
            assert!(exact(&plan).is_err(), "{key}");
        }
    }

    #[test]
    fn exact_scalar_readback_allows_only_the_float_round_trip() {
        for point in [0.001, 0.825, request_fps()] {
            assert!(confirmed(Some(point), point));
            assert!(confirmed(Some(f64::from(point as f32)), point));
            assert!(!confirmed(Some(point + 1e-8), point));
            assert!(!confirmed(Some(point - 0.001), point));
            assert!(!confirmed(None, point));
        }
    }

    fn request_fps() -> f64 {
        VtConfig::read(&request()).unwrap().fps()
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
