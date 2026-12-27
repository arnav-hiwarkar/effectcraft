//! Process-local encoder preference. The compositor is selected independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Session,
    Software,
    Helpers,
    Hardware,
}

pub(super) fn select(values: &[&str], helpers: bool, vt_point: bool) -> Result<Choice, &'static str> {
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
    fn explicit_choices_never_silently_replace_a_helper_or_quality_point() {
        for mode in ["auto", "software"] {
            assert!(select(&[mode], true, false).is_err());
            assert!(select(&[mode], false, true).is_err());
        }
        assert!(select(&["hardware"], false, false).is_err());
        assert!(select(&["hardware"], true, true).is_err());
        assert!(select(&["software", "hardware"], true, false).is_err());
        assert!(select(&["unknown"], false, false).is_err());
        assert_eq!(select(&[], true, true), Ok(Choice::Helpers));
        assert_eq!(select(&["auto"], false, false), select(&[], false, false));
        assert_eq!(select(&["hardware"], true, false), Ok(Choice::Hardware));
        assert_eq!(select(&["software"], false, false), Ok(Choice::Software));
    }
}
