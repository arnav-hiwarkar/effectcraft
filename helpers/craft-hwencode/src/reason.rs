use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable wire codes. Display text can change independently of the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Disabled,
    NoDevice,
    DriverTooOld,
    CodecUnsupported,
    ProfileUnsupported,
    BitDepthUnsupported,
    ChromaUnsupported,
    AlphaUnsupported,
    RateModeUnsupported,
    RateValueUnsupported,
    ResolutionUnsupported,
    FrameRateUnsupported,
    KeyIntervalUnsupported,
    ColourUnsupported,
    HdrUnsupported,
    LowPowerUnsupported,
    SessionLimit,
    ProbeCrashed,
    ProbeFrameFailed,
    Blacklisted,
    AdapterMismatch,
    HelperMissing,
    VersionMismatch,
    SurfaceImportFailed,
    QualityPolicy,
    SettingsMismatch,
    InvalidMessage,
    InvalidSlot,
    InvalidPacket,
    InvalidState,
    HelperCrashed,
    Timeout,
    Cancelled,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Disabled => "Hardware encoding was turned off.",
            Self::NoDevice => "No matching encoder was found.",
            Self::DriverTooOld => "The encoder requires a newer driver.",
            Self::CodecUnsupported => "The encoder cannot encode this codec.",
            Self::ProfileUnsupported => "The requested profile is unavailable.",
            Self::BitDepthUnsupported => "The requested bit depth is unavailable.",
            Self::ChromaUnsupported => "The requested chroma format is unavailable.",
            Self::AlphaUnsupported => "The requested alpha mode is unavailable.",
            Self::RateModeUnsupported => "The requested rate control mode is unavailable.",
            Self::RateValueUnsupported => "The bitrate or quality level is outside the supported range.",
            Self::ResolutionUnsupported => "The picture size or alignment is unsupported.",
            Self::FrameRateUnsupported => "The frame rate is unsupported.",
            Self::KeyIntervalUnsupported => "The keyframe interval is unsupported.",
            Self::ColourUnsupported => "The requested colour settings are unavailable.",
            Self::HdrUnsupported => "The encoder cannot carry the requested HDR metadata.",
            Self::LowPowerUnsupported => "The requested power mode is unavailable.",
            Self::SessionLimit => "All encoder sessions are in use.",
            Self::ProbeCrashed => "The probe process stopped unexpectedly.",
            Self::ProbeFrameFailed => "The probe could not produce a valid sample.",
            Self::Blacklisted => "Probing is blocked for this device and driver.",
            Self::AdapterMismatch => "The encoder selected a different adapter.",
            Self::HelperMissing => "The video helper is missing.",
            Self::VersionMismatch => "The video protocol versions are incompatible.",
            Self::SurfaceImportFailed => "The encoder could not import the surface.",
            Self::QualityPolicy => "The encoder cannot meet the requested quality policy.",
            Self::SettingsMismatch => "The encoder changed the negotiated settings.",
            Self::InvalidMessage => "The video helper message is invalid.",
            Self::InvalidSlot => "The frame slot or plane layout is invalid.",
            Self::InvalidPacket => "An encoded packet failed validation.",
            Self::InvalidState => "The encoder operation is out of sequence.",
            Self::HelperCrashed => "The encoder process stopped unexpectedly.",
            Self::Timeout => "The encoder missed its deadline.",
            Self::Cancelled => "Encoding was cancelled.",
        })
    }
}

impl std::error::Error for Refusal {}
