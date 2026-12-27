//! Closed operator choices. A row describes a possible request, not a
//! successful device query. Keep hello and the pre-spawn check in sync.
use std::process::Command;

use super::{Codec, Result, encoder::Rate, intel, invalid};

#[derive(Clone, Copy)]
pub(super) enum Modes {
    Default,
    Bitrate,
    Tuned { tune: Tune, cqp: bool, clone_probe: bool, b1: bool },
}

#[derive(Clone, Copy)]
pub(super) enum Tune {
    NvencDefault,
    Amf(&'static str),
    Qsv(intel::Trial),
    Vaapi(intel::Trial),
}

impl Tune {
    fn label(self) -> String {
        match self {
            Self::NvencDefault => "default".into(),
            Self::Amf(preset) => preset.into(),
            Self::Qsv(trial) => trial.label(),
            Self::Vaapi(trial) => format!("surface-{}", trial.label()),
        }
    }
}

impl Modes {
    pub fn parse(value: &str, api: &str, intel: bool, reorder: bool, rate: Rate, explicit_rate: bool) -> Result<Self> {
        let (value, clone_probe, b1) = if api == "vaapi" {
            let mode = value.strip_prefix("surface-").ok_or_else(|| invalid("expected a VAAPI surface trial"))?;
            (mode, false, false)
        } else if let Some(mode) = value.strip_prefix("b1-") {
            (mode, false, true)
        } else if let Some(mode) = value.strip_prefix("clone-") {
            (mode, true, false)
        } else {
            (value, false, false)
        };
        if b1 != reorder {
            return Err(invalid("reordering requires the explicit b1 VBR trial"));
        }
        let (preset, control) = value.split_once('-').ok_or_else(|| invalid("missing rate mode"))?;
        let tune = match (api, preset) {
            ("nvenc", "default") if b1 => Tune::NvencDefault,
            ("vaapi", _) => Tune::Vaapi(intel::Trial::parse(preset, api, intel, reorder)?),
            ("qsv", _) => Tune::Qsv(intel::Trial::qsv_preset(preset, intel)?),
            ("amf", "speed") => Tune::Amf("speed"),
            ("amf", "balanced") => Tune::Amf("balanced"),
            ("amf", "quality") => Tune::Amf("quality"),
            _ => return Err(invalid("unsupported encoder mode or API")),
        };
        let cqp = match control {
            "vbr" if matches!(rate, Rate::Vbr) => false,
            "cqp" if !explicit_rate && !b1 => true,
            _ => return Err(invalid("unsupported or conflicting encoder rate mode")),
        };
        Ok(Self::Tuned { tune, cqp, clone_probe, b1 })
    }

    pub fn b1(self) -> bool {
        matches!(self, Self::Tuned { b1: true, .. })
    }

    pub fn clone_probe(self) -> bool {
        matches!(self, Self::Tuned { clone_probe: true, .. })
    }

    pub fn surface_probe(self) -> bool {
        matches!(self, Self::Tuned { tune: Tune::Vaapi(_), .. })
    }

    pub fn controls(self, codec: Codec) -> &'static [&'static str] {
        match (self, codec) {
            (Self::Tuned { cqp: true, .. }, Codec::Hevc) => &["hevc_cqp"],
            (Self::Tuned { cqp: true, .. }, _) => &[],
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
            Self::Tuned { tune, cqp, clone_probe, b1 } => {
                let prefix = match (b1, clone_probe) {
                    (true, _) => "b1-",
                    (_, true) => "clone-",
                    _ => "",
                };
                let control = if cqp { "cqp" } else { "vbr" };
                Some(format!("{prefix}{}-{control}", tune.label()))
            }
            Self::Default | Self::Bitrate => None,
        }
    }

    pub fn apply(self, command: &mut Command) -> Result<()> {
        match self {
            Self::Tuned { tune: Tune::Amf(preset), .. } => {
                // AMF's quality/speed preset is independent of usage. There
                // is no equivalent of QSV's low_power switch here.
                command.args(["-quality", preset]);
            }
            Self::Tuned { tune: Tune::Qsv(trial), .. } => trial.apply(command, "qsv")?,
            Self::Tuned { tune: Tune::Vaapi(trial), .. } => trial.apply(command, "vaapi")?,
            // NVENC already sets the GPU, forced IDR, delay and lookahead
            // in the reorder path. Leave the hardware preset unchanged.
            Self::Tuned { tune: Tune::NvencDefault, .. } | Self::Default | Self::Bitrate => {}
        }
        Ok(())
    }

    pub fn qsv_depth(self) -> &'static str {
        // Leave room for upload and driver latency inside the existing
        // eight-picture delivery bound. Never enlarge the host exchange.
        match self {
            Self::Tuned { tune: Tune::Qsv(_), .. } => "4",
            _ => "1",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_b1_requires_its_own_vbr_mode_and_reordering() {
        let parse = |name, reorder, rate| Modes::parse(name, "nvenc", false, reorder, rate, false);
        let mode = parse("b1-default-vbr", true, Rate::Vbr).unwrap();
        assert!(mode.b1());
        assert_eq!(mode.label().as_deref(), Some("b1-default-vbr"));
        assert!(mode.check(Codec::Hevc, true).is_err());
        assert!(parse("b1-default-vbr", false, Rate::Vbr).is_err());
        assert!(parse("b1-default-vbr", true, Rate::Cbr).is_err());
        assert!(parse("b1-default-cqp", true, Rate::Vbr).is_err());
        assert!(parse("default-vbr", false, Rate::Vbr).is_err());
        assert!(parse("b1-speed-vbr", true, Rate::Vbr).is_err());
    }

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
            ("qsv", "clone-clone-lp1-cqp"),
            ("nvenc", "clone-speed-vbr"),
            ("mf", "clone-speed-vbr"),
            ("vaapi", "clone-std7-cqp"),
            ("vaapi", "surface-clone-lp2-cqp"),
            ("vaapi", "surface-std4-cbr"),
            ("qsv", "surface-lp7-vbr"),
        ] {
            assert!(parse(api, name, true, false, None).is_err());
        }
        assert!(parse("qsv", "lp7-cqp", false, false, None).is_err());
        assert!(parse("vaapi", "surface-lp7-cqp", false, false, None).is_err());
        for (api, preset) in [("amf", "balanced"), ("qsv", "std4"), ("vaapi", "surface-std4")] {
            let b1 = format!("b1-{preset}-vbr");
            assert!(parse(api, &b1, true, false, None).is_err());
            assert!(parse(api, &b1, true, true, Some(Rate::Cbr)).is_err());
            assert!(parse(api, &format!("b1-{preset}-cqp"), true, true, None).is_err());
            assert!(parse(api, &format!("b1-clone-{preset}-vbr"), true, true, None).is_err());
            for mode in ["vbr", "cqp"] {
                let name = format!("{preset}-{mode}");
                assert!(parse(api, &name, true, true, None).is_err());
                assert!(parse(api, &format!("clone-{name}"), true, true, None).is_err());
                assert!(parse(api, &name, true, false, Some(Rate::Cbr)).is_err());
                assert_eq!(parse(api, &name, true, false, Some(Rate::Vbr)).is_ok(), mode == "vbr");
            }
        }
    }
}
