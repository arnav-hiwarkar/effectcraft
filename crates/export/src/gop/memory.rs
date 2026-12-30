//! Working-set estimates for admission and opening. The packet queue has its own credits.
const LEGACY: u64 = 320 << 20;

pub(super) fn budget(enabled: bool, free: Option<u64>) -> u64 {
    // Leave room for frame batches, caches, other jobs and estimation error.
    if enabled { free.map_or(LEGACY, |bytes| (bytes / 4).min(2 << 30)) } else { LEGACY }
}

pub(super) fn picture(w: u32, h: u32) -> u64 {
    // RGBA, planes, references and motion search, including thin-frame padding.
    (u64::from(w.max(128)) * u64::from(h.max(128))).saturating_mul(40)
}

pub(super) fn limit(bytes: u64, picture: u64, alpha: bool, decoder: u64, groups: u64, threads: usize) -> (usize, usize) {
    let cost = picture.saturating_mul(if alpha { 2 } else { 1 }).saturating_add(decoder);
    let lanes = (threads as u64).min(16).min(bytes / cost).min(groups).max(1);
    (lanes as usize, usize::try_from(cost).unwrap_or(usize::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gop_budget_requires_opt_in_and_headroom() {
        let uhd = picture(3840, 2160);
        let width = |enabled, free| limit(budget(enabled, free), uhd, false, 0, 12, 8).0;
        assert_eq!(width(false, Some(32 << 30)), 1);
        assert_eq!(width(true, None), 1);
        assert_eq!(width(true, Some(0)), 1);
        assert_eq!(width(true, Some(4 << 30)), 3);
        assert_eq!(width(true, Some(u64::MAX)), 6);
    }

    #[test]
    fn gop_budget_charges_decoders_alpha_and_respects_smaller_limits() {
        let uhd = picture(3840, 2160);
        let bytes = budget(true, Some(8 << 30));
        assert_eq!(limit(bytes, uhd, false, uhd, 8, 8), (3, 663_552_000));
        assert_eq!(limit(bytes, uhd, true, uhd, 8, 8).0, 2);
        assert_eq!(limit(bytes, uhd, false, 0, 2, 8).0, 2);
        assert_eq!(limit(bytes, uhd, false, 0, 8, 1).0, 1);
        assert_eq!(limit(bytes, picture(0, 0), false, 0, 40, 32).0, 16);
        assert_eq!(limit(bytes, picture(u32::MAX, u32::MAX), true, uhd, 8, 8).0, 1);
    }
}
