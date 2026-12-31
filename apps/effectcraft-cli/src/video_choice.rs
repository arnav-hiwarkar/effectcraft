//! Process-local encoder preference. The compositor is selected independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Session,
    Software,
    Helpers,
    Hardware,
    CalibratedHardware,
}

pub(super) fn select(values: &[&str], helpers: bool, vt_point: bool, calibrated: bool) -> Result<Choice, &'static str> {
    if calibrated {
        return match values {
            ["hardware"] if !helpers && !vt_point => Ok(Choice::CalibratedHardware),
            _ => Err("--require-calibration needs --video-encoder hardware without explicit helpers or VT points"),
        };
    }
    match values {
        [] if helpers => Ok(Choice::Helpers),
        [] if vt_point => Err("--vt-quality-permille requires --video-helper"),
        [] => Ok(Choice::Session),
        ["auto" | "software"] if helpers || vt_point => Err("auto and software cannot be combined with explicit video helpers or VT points"),
        ["auto"] => Ok(Choice::Session),
        ["software"] => Ok(Choice::Software),
        ["hardware"] if !helpers => Err("--video-encoder hardware requires a trusted --video-helper such as vt-probe=ABSOLUTE_PATH"),
        ["hardware"] if vt_point => Err("hardware probes require bitrate control without a raw VT point"),
        ["hardware"] => Ok(Choice::Hardware),
        [_] => Err("--video-encoder expects auto, hardware or software"),
        _ => Err("supply only one --video-encoder"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_never_replaces_an_explicit_provider_or_relaxes_a_choice() {
        assert_eq!(select(&["hardware"], false, false, true), Ok(Choice::CalibratedHardware));
        for values in [&[][..], &["auto"], &["software"], &["hardware", "auto"]] {
            assert!(select(values, false, false, true).is_err());
        }
        assert!(select(&["hardware"], true, false, true).is_err());
        assert!(select(&["hardware"], false, true, true).is_err());
    }

    #[test]
    fn explicit_choices_never_silently_replace_a_helper_or_quality_point() {
        for mode in ["auto", "software"] {
            assert!(select(&[mode], true, false, false).is_err());
            assert!(select(&[mode], false, true, false).is_err());
        }
        assert!(select(&["hardware"], false, false, false).is_err());
        assert!(select(&["hardware"], true, true, false).is_err());
        assert!(select(&["software", "hardware"], true, false, false).is_err());
        assert!(select(&["unknown"], false, false, false).is_err());
        assert_eq!(select(&[], true, true, false), Ok(Choice::Helpers));
        assert_eq!(select(&["auto"], false, false, false), select(&[], false, false, false));
        assert_eq!(select(&["hardware"], true, false, false), Ok(Choice::Hardware));
        assert_eq!(select(&["software"], false, false, false), Ok(Choice::Software));
    }
}
