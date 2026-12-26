use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateMode {
    BitratePeak,
    Cbr,
    ConstantQuality,
    QualityCapped,
}

/// Quality levels are normalized intent (0..=1), never a vendor QP or CRF.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum RateIntent {
    BitratePeak { kbps: u32, peak_kbps: u32 },
    Cbr { kbps: u32 },
    ConstantQuality { level: f32 },
    QualityCapped { level: f32, peak_kbps: u32 },
}

impl RateIntent {
    pub fn mode(self) -> RateMode {
        match self {
            Self::BitratePeak { .. } => RateMode::BitratePeak,
            Self::Cbr { .. } => RateMode::Cbr,
            Self::ConstantQuality { .. } => RateMode::ConstantQuality,
            Self::QualityCapped { .. } => RateMode::QualityCapped,
        }
    }

    pub(crate) fn fits(self, max_kbps: u32) -> bool {
        let valid = |level: f32| (0.0..=1.0).contains(&level);
        match self {
            Self::BitratePeak { kbps, peak_kbps } => kbps > 0 && kbps <= peak_kbps && peak_kbps <= max_kbps,
            Self::Cbr { kbps } => (1..=max_kbps).contains(&kbps),
            Self::ConstantQuality { level } => valid(level),
            Self::QualityCapped { level, peak_kbps } => valid(level) && (1..=max_kbps).contains(&peak_kbps),
        }
    }
}
