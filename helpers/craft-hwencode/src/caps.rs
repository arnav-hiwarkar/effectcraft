use serde::{Deserialize, Serialize};

use crate::{AdapterKey, Chroma, Codec, Colour, Plan, Profile, QualityIntent, RateMode, Refusal};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    #[serde(rename = "videotoolbox")]
    Vt,
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    Mock,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCaps {
    pub adapter: AdapterKey,
    pub backend: Backend,
    pub driver: String,
    pub codecs: Vec<CodecCaps>,
    pub max_w: u32,
    pub max_h: u32,
    /// None means the driver does not report a count. Open can still fail.
    pub sessions_free: Option<u32>,
}

/// One jointly supported combination. For example, advertise 4K30 and
/// 1080p60 in separate entries if the encoder cannot handle 4K60.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodecCaps {
    pub codec: Codec,
    pub profile: Profile,
    pub depth: u8,
    pub chroma: Chroma,
    pub alpha: bool,
    pub min_size: [u32; 2],
    pub max_size: [u32; 2],
    pub alignment: [u32; 2],
    pub max_rate: [u32; 2],
    pub rate_modes: Vec<RateMode>,
    pub max_kbps: u32,
    pub max_keyint: u32,
    pub qualities: Vec<QualityIntent>,
    pub colours: Vec<Colour>,
    pub hdr_static: bool,
    pub low_power: bool,
}

fn fits_size(value: u32, min: u32, max: u32, alignment: u32) -> bool {
    value != 0 && (min..=max).contains(&value) && alignment != 0 && value.is_multiple_of(alignment)
}

fn fits_rate([n, d]: [u32; 2], [max_n, max_d]: [u32; 2]) -> bool {
    n != 0 && d != 0 && max_d != 0 && u64::from(n) * u64::from(max_d) <= u64::from(max_n) * u64::from(d)
}

impl DeviceCaps {
    /// Screen a claim before trying the exact plan in a throwaway session.
    /// Narrow the same set at every step so the first unmet requirement is
    /// deterministic even if enumeration order changes.
    pub fn check(&self, plan: &Plan) -> Result<(), Refusal> {
        use Refusal::*;

        if self.adapter != plan.adapter || plan.adapter.0.is_empty() {
            return Err(AdapterMismatch);
        }
        if self.sessions_free == Some(0) {
            return Err(SessionLimit);
        }
        if plan.width > self.max_w || plan.height > self.max_h {
            return Err(ResolutionUnsupported);
        }

        let mut candidates: Vec<_> = self.codecs.iter().collect();
        let mut require = |matches: fn(&CodecCaps, &Plan) -> bool, reason| {
            candidates.retain(|caps| matches(caps, plan));
            if candidates.is_empty() { Err(reason) } else { Ok(()) }
        };
        require(|c, p| c.codec == p.codec, CodecUnsupported)?;
        require(|c, p| c.profile == p.profile, ProfileUnsupported)?;
        require(|c, p| c.depth == p.depth && p.depth > 0, BitDepthUnsupported)?;
        require(|c, p| c.chroma == p.chroma, ChromaUnsupported)?;
        require(|c, p| c.alpha == p.alpha, AlphaUnsupported)?;
        require(
            |c, p| fits_size(p.width, c.min_size[0], c.max_size[0], c.alignment[0]) && fits_size(p.height, c.min_size[1], c.max_size[1], c.alignment[1]),
            ResolutionUnsupported,
        )?;
        require(|c, p| fits_rate(p.rate, c.max_rate), FrameRateUnsupported)?;
        require(|c, p| (1..=c.max_keyint).contains(&p.keyint), KeyIntervalUnsupported)?;
        require(|c, p| c.rate_modes.contains(&p.rate_control.mode()), RateModeUnsupported)?;
        require(|c, p| p.rate_control.fits(c.max_kbps), RateValueUnsupported)?;
        require(|c, p| c.colours.contains(&p.colour), ColourUnsupported)?;
        require(|c, p| p.hdr.is_none() || c.hdr_static, HdrUnsupported)?;
        require(|c, p| c.low_power == p.low_power, LowPowerUnsupported)?;
        require(|c, p| c.qualities.contains(&p.quality), QualityPolicy)
    }
}
