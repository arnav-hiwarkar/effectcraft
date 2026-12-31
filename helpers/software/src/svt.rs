//! Opt-in offline recipes. These are calibration seeds, not measured quality levels.
use crate::{Provider, Request};

pub const SVT_VERSION: &str = "4.3.1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvtTier {
    Draft,
    Fast,
    Balanced,
    Quality,
    Archival,
}

/// Limited-range planar 4:2:0. Ten-bit samples are low-aligned little-endian words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvtColor {
    Rec709,
    Rec709Ten,
    Bt2020Pq,
    Bt2020Hlg,
}

impl SvtColor {
    pub(super) fn codes(self) -> [&'static str; 3] {
        match self {
            Self::Rec709 | Self::Rec709Ten => ["1", "1", "1"],
            Self::Bt2020Pq => ["9", "16", "9"],
            Self::Bt2020Hlg => ["9", "18", "9"],
        }
    }
}

impl SvtTier {
    /// First seed for HD, second for UHD. HDR is determined by transfer, never depth.
    pub fn controls(self, width: u32, height: u32, color: SvtColor) -> (u8, u8) {
        let uhd = width.saturating_mul(height) >= 3840 * 2160;
        let (preset, hd_crf) = match self {
            Self::Draft => (if uhd { 9 } else { 10 }, 38),
            Self::Fast => (8, 32),
            Self::Balanced => (6, 28),
            Self::Quality => (4, 24),
            Self::Archival => (2, 18),
        };
        let hdr = matches!(color, SvtColor::Bt2020Pq | SvtColor::Bt2020Hlg);
        (preset, hd_crf + 2 * u8::from(uhd) - 2 * u8::from(hdr))
    }
}

impl Request {
    pub fn offline_svt(self) -> Option<(u8, u8)> {
        match self.provider {
            Provider::SvtAv1Offline(crf) => Some((10, crf)),
            Provider::SvtAv1Tier { tier, color, .. } => Some(tier.controls(self.width, self.height, color)),
            _ => None,
        }
    }

    // Conservative per-encoder headroom, in HD-sized blocks. Level zero can
    // mean automatic, so reject insufficient budgets before constructing argv.
    pub(super) fn svt_ram_limit(self) -> u32 {
        let Provider::SvtAv1Tier { ram_bytes, .. } = self.provider else { return 2 };
        let blocks = self.width.saturating_mul(self.height).div_ceil(1920 * 1080);
        let unit = u64::from(blocks) << 30;
        if ram_bytes < unit * 2 {
            0
        } else if ram_bytes < unit * 6 {
            1
        } else {
            2
        }
    }

    /// Encode-node identity for the tiered helper. Pair with the rendered
    /// source digest. Include the exact arguments actually sent to the child.
    pub fn svt_recipe_key(self, pin: [u8; 32]) -> Option<Vec<u8>> {
        if !matches!(self.provider, Provider::SvtAv1Tier { .. }) {
            return None;
        }
        let mut key = b"effectcraft/svt-tier/v1\0".to_vec();
        key.extend(pin);
        key.extend(SVT_VERSION.as_bytes());
        for arg in self.argv() {
            key.push(0);
            key.extend(arg.as_bytes());
        }
        Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(tier: SvtTier, color: SvtColor, gib: u64) -> Request {
        Request {
            provider: Provider::SvtAv1Tier { tier, color, ram_bytes: gib << 30 },
            width: 1920,
            height: 1080,
            fps_num: 30,
            fps_den: 1,
            frames: 60,
            keyint: 60,
            target_kbps: 0,
            threads: 16,
        }
    }

    fn flag(request: Request, name: &str) -> u8 {
        let args = request.argv();
        let mut values = args.windows(2).filter(|pair| pair[0] == name);
        let value = values.next().unwrap()[1].parse().unwrap();
        assert!(values.next().is_none());
        value
    }

    #[test]
    fn offline_cli_tracks_tier_resolution_and_transfer_independently() {
        use SvtTier::*;
        for (tier, preset, crf) in [(Draft, 10, 38), (Fast, 8, 32), (Balanced, 6, 28), (Quality, 4, 24), (Archival, 2, 18)] {
            let hd = trial(tier, SvtColor::Rec709, 32);
            let uhd = Request { width: 3840, height: 2160, ..hd };
            assert_eq!((flag(hd, "--preset"), flag(hd, "--crf")), (preset, crf));
            assert_eq!(flag(uhd, "--preset"), if tier == Draft { 9 } else { preset });
            assert_eq!(flag(uhd, "--crf"), crf + 2);
            for (color, transfer) in [(SvtColor::Rec709Ten, 1), (SvtColor::Bt2020Pq, 16), (SvtColor::Bt2020Hlg, 18)] {
                let movie = trial(tier, color, 32);
                assert_eq!(flag(movie, "--input-depth"), 10);
                assert_eq!(flag(movie, "--transfer-characteristics"), transfer);
                assert_eq!(flag(movie, "--crf"), if transfer == 1 { crf } else { crf - 2 });
                assert_eq!(movie.plane_bytes(), hd.plane_bytes().map(|n| 2 * n));
            }
        }
    }

    #[test]
    fn ram_can_only_reduce_parallelism_and_never_select_auto() {
        let movie = |gib| Request { width: 3840, height: 2160, ..trial(SvtTier::Fast, SvtColor::Rec709, gib) };
        assert!(movie(0).validate().is_err());
        assert!(movie(7).validate().is_err());
        movie(8).validate().unwrap();
        let capped = flag(movie(8), "--lp");
        assert!(capped > 0 && capped < flag(movie(32), "--lp"));
        assert_eq!(flag(Request { threads: 1, ..movie(32) }, "--lp"), capped);
        assert!(Request { target_kbps: 500, ..movie(32) }.validate().is_err());
    }

    #[test]
    fn recipe_key_binds_build_and_effective_settings_not_unused_ram() {
        let key = |r: Request| r.svt_recipe_key([1; 32]).unwrap();
        let base = trial(SvtTier::Fast, SvtColor::Rec709, 8);
        assert_eq!(key(base), key(trial(SvtTier::Fast, SvtColor::Rec709, 16)));
        assert_ne!(key(base), base.svt_recipe_key([2; 32]).unwrap());
        assert_ne!(key(base), key(trial(SvtTier::Fast, SvtColor::Rec709, 2)));
        assert_ne!(key(base), key(trial(SvtTier::Balanced, SvtColor::Rec709, 8)));
        assert_ne!(key(trial(SvtTier::Fast, SvtColor::Bt2020Pq, 8)), key(trial(SvtTier::Fast, SvtColor::Bt2020Hlg, 8)));
        assert_ne!(key(base), key(Request { keyint: 90, ..base }));
        assert!(key(base).windows(SVT_VERSION.len()).any(|part| part == SVT_VERSION.as_bytes()));
    }
}
