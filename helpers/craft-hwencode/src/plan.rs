use serde::{Deserialize, Serialize};

use crate::RateIntent;

/// Stable platform identity (e.g. a LUID or PCI address), never an enumeration index.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdapterKey(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
    ProRes,
}

/// Profile names are scoped to the codec. A capability must match both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Baseline,
    Main,
    High,
    Main10,
    Main42210,
    Main444,
    Professional,
    Profile0,
    Profile2,
    ProRes422,
    ProRes422Hq,
    ProRes4444,
    ProRes4444Xq,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Chroma {
    Yuv420,
    Yuv422,
    Yuv444,
    Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    Limited,
    Full,
}

/// H.273 code points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colour {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub range: Range,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HdrStatic {
    /// Green, blue, red and white xy coordinates in units of 0.00002.
    pub primaries_xy: [[u16; 2]; 3],
    pub white_xy: [u16; 2],
    /// Minimum and maximum in units of 0.0001 cd/m².
    pub mastering_luminance: [u32; 2],
    pub max_cll: u16,
    pub max_fall: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityIntent {
    Draft,
    Balanced,
    Quality,
    Archive,
}

/// Everything the encoder must honour, including non-default colour and power choices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub adapter: AdapterKey,
    pub codec: Codec,
    pub profile: Profile,
    pub depth: u8,
    pub chroma: Chroma,
    pub alpha: bool,
    pub width: u32,
    pub height: u32,
    /// Frames per second as [numerator, denominator].
    pub rate: [u32; 2],
    pub keyint: u32,
    pub rate_control: RateIntent,
    pub quality: QualityIntent,
    pub colour: Colour,
    pub hdr: Option<HdrStatic>,
    pub low_power: bool,
}
