//! Explicit trials only. A successful encoder open cannot attest which
//! hardware block ran or whether a driver rounded the requested level.
use std::process::Command;

use super::{Result, invalid};

#[derive(Clone, Copy)]
pub(super) struct Trial {
    low_power: bool,
    level: u8,
}

impl Trial {
    pub fn parse(value: &str, api: &str, intel: bool, reorder: bool) -> Result<Self> {
        if !intel || !matches!(api, "qsv" | "vaapi") || reorder {
            return Err(invalid("encoder trial needs Intel QSV or VAAPI and zero B-frames"));
        }
        Self::preset(value)
    }

    pub fn qsv_preset(value: &str, intel: bool) -> Result<Self> {
        if !intel {
            return Err(invalid("QSV mode requires an Intel device"));
        }
        Self::preset(value)
    }

    fn preset(value: &str) -> Result<Self> {
        let (low_power, level) = match value.as_bytes() {
            [b'l', b'p', digit @ b'1'..=b'7'] => (true, digit - b'0'),
            [b's', b't', b'd', digit @ b'1'..=b'7'] => (false, digit - b'0'),
            _ => return Err(invalid("expected lp1 through lp7 or std1 through std7")),
        };
        Ok(Self { low_power, level })
    }

    pub fn label(self) -> String {
        format!("{}{}", if self.low_power { "lp" } else { "std" }, self.level)
    }

    pub fn apply(self, c: &mut Command, api: &str) -> Result<()> {
        c.args(["-low_power", if self.low_power { "1" } else { "0" }]);
        match api {
            // QSV exposes the oneVPL target usage as a numeric preset.
            "qsv" => c.arg("-preset:v"),
            // VA quality levels are driver-specific. Never change global_quality
            // or quantizers to simulate a faster target usage.
            "vaapi" => c.arg("-compression_level:v"),
            _ => return Err(invalid("unsupported provider for encoder trial")),
        };
        c.arg(self.level.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_trials_change_only_power_and_use_the_provider_speed_control() {
        for (api, control) in [("qsv", "-preset:v"), ("vaapi", "-compression_level:v")] {
            for level in 1..=7 {
                for (prefix, power) in [("lp", "1"), ("std", "0")] {
                    let name = format!("{prefix}{level}");
                    let trial = Trial::parse(&name, api, true, false).unwrap();
                    let mut command = Command::new("ffmpeg");
                    trial.apply(&mut command, api).unwrap();
                    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                    assert_eq!(args, ["-low_power", power, control, &level.to_string()]);
                    assert_eq!(trial.label(), name);
                }
            }
        }
    }

    #[test]
    fn refuses_ambiguous_levels_non_intel_devices_and_reordering() {
        for bad in ["", "lp0", "lp8", "lp01", "std", "lp4 -b:v 1", "std-1"] {
            assert!(Trial::parse(bad, "qsv", true, false).is_err());
        }
        assert!(Trial::parse("lp4", "vaapi", false, false).is_err());
        assert!(Trial::parse("lp4", "nvenc", true, false).is_err());
        assert!(Trial::parse("lp4", "qsv", true, true).is_err());
    }
}
