use std::ffi::OsStr;

// Report one reason per opt-in admission. Packet-only and forced one-frame
// windows cannot shrink, regardless of screen mode or the session ceiling.
pub(super) fn decline(remux: bool, requested: u64, budget: u64) -> Option<&'static str> {
    if remux {
        Some("remux")
    } else if requested <= 1 {
        Some("single-frame request")
    } else if super::vp9_screen_enabled() {
        // Even a smaller PNG reservation can free space for VP9 display packets.
        Some("VP9 screen mode")
    } else if budget == usize::MAX as u64 {
        Some("unlimited session budget")
    } else {
        None
    }
}

// Only the session ceiling includes resident holders. Free RAM already
// accounts for them. reserve() debits live windows separately under lock.
pub(super) fn limit(flag: Option<&OsStr>, available: u64, budget: u64, held: impl FnOnce() -> u64) -> u64 {
    let session = if flag == Some(OsStr::new("1")) { budget.saturating_sub(held()) } else { budget };
    available.min(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_windows_decline_even_with_an_unlimited_budget() {
        for budget in [100, usize::MAX as u64] {
            assert_eq!(decline(true, 1, budget), decline(true, 8, budget));
            assert_eq!(decline(true, 1, budget), Some("remux"));
            assert_eq!(decline(false, 1, budget), Some("single-frame request"));
        }
    }

    #[test]
    fn off_preserves_legacy_limit_without_sampling() {
        for flag in [None, Some("0"), Some(""), Some("true"), Some("01")] {
            for available in [0, 20, 100, u64::MAX] {
                for budget in [0, 60, u64::MAX] {
                    assert_eq!(limit(flag.map(OsStr::new), available, budget, || panic!("sampled holders")), available.min(budget));
                }
            }
        }
    }

    #[test]
    fn only_session_headroom_is_debited() {
        let admit = |available, held| limit(Some(OsStr::new("1")), available, 100, || held);
        assert_eq!(admit(80, 60), 40);
        assert_eq!(admit(20, 60), 20);
        assert_eq!(admit(80, 0), 80);
        assert_eq!(admit(80, 100), 0);
        assert_eq!(admit(80, u64::MAX), 0);
    }
}
