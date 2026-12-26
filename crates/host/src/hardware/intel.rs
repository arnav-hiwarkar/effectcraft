//! Operator-only, paired speed trials. Treat the helper's reply as a
//! request receipt, never as readback of effective hardware settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Trial {
    low_power: bool,
    level: u8,
}

impl Trial {
    pub fn parse(name: &str) -> Option<Self> {
        let (low_power, level) = match name.as_bytes() {
            [b'l', b'p', digit @ b'1'..=b'7'] => (true, digit - b'0'),
            [b's', b't', b'd', digit @ b'1'..=b'7'] => (false, digit - b'0'),
            _ => return None,
        };
        Some(Self { low_power, level })
    }

    pub fn argument(self) -> String {
        format!("--intel-tune={}{}", if self.low_power { "lp" } else { "std" }, self.level)
    }

    pub fn describe(self, receipt: Option<&str>, reorder: u32, qsv: bool) -> Option<String> {
        if reorder != 0 || receipt.and_then(Self::parse) != Some(self) {
            return None;
        }
        let power = if self.low_power { "on" } else { "off" };
        let speed = if qsv { "target usage" } else { "compression level" };
        Some(format!("experimental low power {power}, {speed} {} requested, bytes may change", self.level))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_requires_matching_power_speed_and_no_decode_lead() {
        let trial = Trial::parse("lp4").unwrap();
        assert!(trial.describe(Some("lp4"), 0, true).unwrap().contains("target usage"));
        assert!(trial.describe(Some("lp4"), 0, false).unwrap().contains("compression level"));
        for other in [None, Some("std4"), Some("lp7"), Some("lp04"), Some("lp4\n")] {
            assert!(trial.describe(other, 0, true).is_none());
        }
        assert!(trial.describe(Some("lp4"), 1, true).is_none());
        for name in ["lp1", "lp7", "std2", "std4"] {
            let flag = Trial::parse(name).unwrap().argument();
            assert_eq!(flag.strip_prefix("--intel-tune="), Some(name));
        }
    }
}
