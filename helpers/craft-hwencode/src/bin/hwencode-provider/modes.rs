//! Closed operator choices. A row describes a possible request, not a
//! successful device query. Keep hello and the pre-spawn check in sync.
use std::process::Command;

use super::{Codec, Result, encoder::Rate, intel, invalid};

#[derive(Clone, Copy)]
pub(super) enum Modes {
    Default,
    Bitrate,
    Vbr(Tune),
    Cqp(Tune),
}

#[derive(Clone, Copy)]
pub(super) enum Tune {
    Amf(&'static str),
    Qsv(intel::Trial),
}

impl Tune {
    fn label(self) -> String {
        match self {
            Self::Amf(preset) => preset.into(),
            Self::Qsv(trial) => trial.label(),
        }
    }
}

impl Modes {
    pub fn parse(value: &str, api: &str, intel: bool, reorder: bool, rate: Rate, explicit_rate: bool) -> Result<Self> {
        if reorder {
            return Err(invalid("encoder modes require zero B pictures"));
        }
        let (preset, control) = value.split_once('-').ok_or_else(|| invalid("missing rate mode"))?;
        let tune = match (api, preset) {
            ("qsv", _) => Tune::Qsv(intel::Trial::parse(preset, api, intel, reorder)?),
            ("amf", "speed") => Tune::Amf("speed"),
            ("amf", "balanced") => Tune::Amf("balanced"),
            ("amf", "quality") => Tune::Amf("quality"),
            _ => return Err(invalid("unsupported encoder mode or API")),
        };
        match control {
            "vbr" if matches!(rate, Rate::Vbr) => Ok(Self::Vbr(tune)),
            "cqp" if !explicit_rate => Ok(Self::Cqp(tune)),
            _ => Err(invalid("unsupported or conflicting encoder rate mode")),
        }
    }

    pub fn controls(self, codec: Codec) -> &'static [&'static str] {
        match (self, codec) {
            (Self::Cqp(_), Codec::Hevc) => &["hevc_cqp"],
            (Self::Cqp(_), _) => &[],
            (Self::Default, Codec::Hevc) => &["bitrate", "hevc_cqp"],
            _ => &["bitrate"],
        }
    }

    pub fn check(self, codec: Codec, fixed: bool) -> Result<()> {
        let control = if fixed { "hevc_cqp" } else { "bitrate" };
        if !self.controls(codec).contains(&control) {
            return Err(invalid("rate control unavailable for this codec and encoder mode"));
        }
        Ok(())
    }

    pub fn label(self) -> Option<String> {
        match self {
            Self::Vbr(tune) => Some(format!("{}-vbr", tune.label())),
            Self::Cqp(tune) => Some(format!("{}-cqp", tune.label())),
            Self::Default | Self::Bitrate => None,
        }
    }

    pub fn apply(self, command: &mut Command) -> Result<()> {
        match self {
            Self::Vbr(Tune::Amf(preset)) | Self::Cqp(Tune::Amf(preset)) => {
                // AMF's quality/speed preset is independent of usage. There
                // is no equivalent of QSV's low_power switch here.
                command.args(["-quality", preset]);
            }
            Self::Vbr(Tune::Qsv(trial)) | Self::Cqp(Tune::Qsv(trial)) => trial.apply(command, "qsv")?,
            Self::Default | Self::Bitrate => {}
        }
        Ok(())
    }

    pub fn qsv_depth(self) -> &'static str {
        // Leave room for upload and driver latency inside the existing
        // eight-picture delivery bound. Never enlarge the host exchange.
        match self {
            Self::Vbr(Tune::Qsv(_)) | Self::Cqp(Tune::Qsv(_)) => "4",
            _ => "1",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_cross_vendor_modes_reordering_and_conflicting_rate_overrides() {
        let parse =
            |api: &str, name: &str, intel, reorder, rate: Option<Rate>| Modes::parse(name, api, intel, reorder, rate.unwrap_or(Rate::Vbr), rate.is_some());
        for (api, name) in [
            ("qsv", "speed-cqp"),
            ("amf", "lp1-vbr"),
            ("vaapi", "std1-cqp"),
            ("nvenc", "quality-vbr"),
            ("qsv", "lp7-cbr"),
            ("amf", "speed-vbr-extra"),
            ("amf", "speed-cqp "),
        ] {
            assert!(parse(api, name, true, false, None).is_err());
        }
        assert!(parse("qsv", "lp7-cqp", false, false, None).is_err());
        for (api, preset) in [("amf", "balanced"), ("qsv", "std4")] {
            for mode in ["vbr", "cqp"] {
                let name = format!("{preset}-{mode}");
                assert!(parse(api, &name, true, true, None).is_err());
                assert!(parse(api, &name, true, false, Some(Rate::Cbr)).is_err());
                assert_eq!(parse(api, &name, true, false, Some(Rate::Vbr)).is_ok(), mode == "vbr");
            }
        }
    }
}
