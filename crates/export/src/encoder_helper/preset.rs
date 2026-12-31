//! Initial speed and quality ladders. Native numbers are settings, not measured
//! equivalences. Calibrate across the full [`super::corpus`] before claiming a gain.

use super::{Av1Config, Backend, MAX_CRF, MAX_PRESET};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Quality,
    Balanced,
    Speed,
    Draft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Usage {
    Good,
    Realtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativePreset {
    SvtAv1 { enc_mode: u8 },
    LibAom { usage: Usage, cpu_used: u8 },
    Kvazaar { preset: &'static str },
}

impl Tier {
    /// Host 0 is slowest and 10 fastest. The default 6 remains Balanced.
    pub fn from_host(preset: u8) -> Self {
        match preset.min(MAX_PRESET) {
            0..=3 => Self::Quality,
            4..=6 => Self::Balanced,
            7..=8 => Self::Speed,
            _ => Self::Draft,
        }
    }

    /// Diagnostic labels. Realtime chroma quality needs a separate check in the sweep.
    pub fn label(self, backend: Backend) -> &'static str {
        match (self, backend) {
            (Self::Draft, Backend::LibAom) => "Draft (realtime, chroma risk)",
            (Self::Speed, Backend::LibAom) => "Speed (realtime, chroma risk)",
            (Self::Draft, _) => "Draft",
            (Self::Speed, _) => "Speed",
            (Self::Balanced, _) => "Balanced",
            (Self::Quality, _) => "Quality",
        }
    }

    pub fn native(self, backend: Backend) -> NativePreset {
        match backend {
            Backend::SvtAv1 => {
                let enc_mode = match self {
                    Self::Quality => 4,
                    Self::Balanced => 6,
                    Self::Speed => 8,
                    Self::Draft => 10,
                };
                NativePreset::SvtAv1 { enc_mode }
            }
            Backend::LibAom => {
                let (usage, cpu_used) = match self {
                    Self::Quality => (Usage::Good, 4),
                    Self::Balanced => (Usage::Good, 6),
                    Self::Speed => (Usage::Realtime, 7),
                    Self::Draft => (Usage::Realtime, 8),
                };
                NativePreset::LibAom { usage, cpu_used }
            }
            Backend::Kvazaar => {
                let preset = match self {
                    Self::Quality => "slow",
                    Self::Balanced => "medium",
                    Self::Speed => "fast",
                    Self::Draft => "veryfast",
                };
                NativePreset::Kvazaar { preset }
            }
        }
    }
}

/// Advance at most one SVT tier. The thresholds are experimental workload
/// estimates in pixels per second, independent of the requested bitrate.
pub(super) fn workload_preset(enabled: bool, config: &Av1Config) -> u8 {
    let host = config.preset;
    if !enabled || host > MAX_PRESET || config.fps_den == 0 {
        return host;
    }
    // Two u16 dimensions and a u32 numerator fit in u64 even at their maxima.
    let pixels = u64::from(config.width) * u64::from(config.height) * u64::from(config.fps_num);
    let den = u64::from(config.fps_den);
    match Tier::from_host(host) {
        Tier::Balanced if pixels >= 1920 * 1080 * 60 * den => 7,
        Tier::Speed if pixels >= 3840 * 2160 * 60 * den => 9,
        _ => host,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityControl {
    SvtAv1 { crf: u8 },
    LibAom { cq: u8 },
    Kvazaar { qp: u8, vaq: u8 },
}

/// The host already divided AV1 qindex by four. With SVT 1.7.0, AQ off
/// and fixed key-frame offset zero, settings 19/22/40/45/63 yielded
/// base_q_idx 76/88/160/180/255. Keep the existing minimum of one.
/// Only Kvazaar needs rescaling to its QP span, pending BD sweeps.
/// Confirm the installed build and its applied controls independently.
pub fn quality_control(backend: Backend, host_crf: u8) -> QualityControl {
    let cq = host_crf.min(MAX_CRF);
    let max = u16::from(MAX_CRF);
    let qp = ((u16::from(cq) * 51 + max / 2) / max) as u8;
    match backend {
        Backend::SvtAv1 => QualityControl::SvtAv1 { crf: cq.max(1) },
        Backend::LibAom => QualityControl::LibAom { cq },
        Backend::Kvazaar => QualityControl::Kvazaar { qp, vaq: 1 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workload_respects_intent_and_opt_in() {
        let mut config = super::super::test_config();
        config.width = 3840;
        config.height = 2160;
        config.fps_num = 60;
        config.fps_den = 1;
        for host in 0..=MAX_PRESET {
            config.preset = host;
            assert_eq!(workload_preset(false, &config), host);
            let chosen = workload_preset(true, &config);
            match Tier::from_host(host) {
                Tier::Quality | Tier::Draft => assert_eq!(chosen, host),
                Tier::Balanced => assert_eq!(Tier::from_host(chosen), Tier::Speed),
                Tier::Speed => assert_eq!(Tier::from_host(chosen), Tier::Draft),
            }
        }
    }

    #[test]
    fn workload_uses_exact_fractional_rates_and_area() {
        let mut config = super::super::test_config();
        config.width = 1920;
        config.height = 1080;
        config.fps_num = 60_000;
        config.fps_den = 1001;
        assert_eq!(workload_preset(true, &config), config.preset);
        config.fps_den = 1000;
        let faster = workload_preset(true, &config);
        assert!(faster > config.preset);
        config.width = 2160;
        config.height = 3840;
        config.fps_num = 15_000;
        assert_eq!(workload_preset(true, &config), faster);
        config.preset = faster;
        assert_eq!(workload_preset(true, &config), faster);
    }

    #[test]
    fn workload_keeps_speed_until_the_exact_4k60_boundary() {
        let mut config = super::super::test_config();
        config.width = 3840;
        config.height = 2160;
        config.preset = 8;
        // One numerator step below 60 fps rounds to 60 in f32.
        config.fps_den = u32::MAX / 60;
        config.fps_num = 60 * config.fps_den - 1;
        assert_eq!(workload_preset(true, &config), config.preset);
        config.fps_num += 1;
        assert_eq!(Tier::from_host(workload_preset(true, &config)), Tier::Draft);
    }

    #[test]
    fn workload_handles_extreme_inputs_without_wraparound() {
        let mut config = super::super::test_config();
        config.width = u16::MAX;
        config.height = u16::MAX;
        config.fps_num = u32::MAX;
        config.fps_den = u32::MAX;
        assert!(workload_preset(true, &config) > config.preset);
        config.fps_den = 0;
        assert_eq!(workload_preset(true, &config), config.preset);
    }

    fn speeds(host: u8) -> [u8; 4] {
        let tier = Tier::from_host(host);
        let NativePreset::SvtAv1 { enc_mode } = tier.native(Backend::SvtAv1) else { panic!() };
        let NativePreset::LibAom { usage, cpu_used } = tier.native(Backend::LibAom) else { panic!() };
        let NativePreset::Kvazaar { preset } = tier.native(Backend::Kvazaar) else { panic!() };
        let rank = match preset {
            "slow" => 0,
            "medium" => 1,
            "fast" => 2,
            "veryfast" => 3,
            _ => panic!("unknown Kvazaar preset"),
        };
        [enc_mode, u8::from(usage == Usage::Realtime), cpu_used, rank]
    }

    #[test]
    fn every_backend_moves_towards_faster_settings() {
        let mut transitions = 0;
        for host in 1..=MAX_PRESET {
            let before = speeds(host - 1);
            let after = speeds(host);
            assert!(before.into_iter().zip(after).all(|(a, b)| a <= b));
            if Tier::from_host(host - 1) != Tier::from_host(host) {
                transitions += 1;
                assert!(before[0] < after[0] && before[2] < after[2] && before[3] < after[3]);
            }
        }
        assert_eq!(transitions, 3);
        assert_eq!(speeds(MAX_PRESET), speeds(u8::MAX));
    }

    fn controls(host: u8) -> [u8; 3] {
        let QualityControl::SvtAv1 { crf } = quality_control(Backend::SvtAv1, host) else { panic!() };
        let QualityControl::LibAom { cq } = quality_control(Backend::LibAom, host) else { panic!() };
        let QualityControl::Kvazaar { qp, .. } = quality_control(Backend::Kvazaar, host) else { panic!() };
        [crf, cq, qp]
    }

    #[test]
    fn quality_preserves_av1_scale_without_reversals_or_wraparound() {
        assert_eq!(controls(0), [1, 0, 0]);
        assert_eq!(controls(MAX_CRF), [63, 63, 51]);
        for host in 1..=u8::MAX {
            assert_eq!(controls(host)[0], host.min(MAX_CRF));
            assert!(controls(host - 1).into_iter().zip(controls(host)).all(|(a, b)| a <= b));
        }
        assert_eq!(controls(u8::MAX), controls(MAX_CRF));
    }
}
