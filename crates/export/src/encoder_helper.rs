//! AV1 v2 session planning and wire format. [`corpus`] evaluates supplied measurements.
//! Negotiating a plan here does not open a CLI provider or confirm its live capabilities.
//! A provider must explicitly implement this protocol before receiving these requests.

use std::io;
use std::ops::RangeInclusive;

use effectcraft_project::ProjectSettings;
use effectcraft_project::render_queue::{Channels, FieldRender, OutputFormat, OutputModule, RateControlMode, VideoCodecOptions, WebmVideoCodec};
use effectcraft_time::FrameRate;

pub mod bdrate;
pub mod corpus;
mod negotiate;
pub mod preset;
pub mod ring;
pub mod session;
mod wire;
pub use negotiate::{Backend, Chroma, Codec, Plan, Reason, Receipt, Refusal, Rejection, Request, negotiate};
pub use wire::{MAX_PACKET_BYTES, Message, OpenReceipt, PROTOCOL};

const MAX_PRESET: u8 = 10;
const MAX_CRF: u8 = 63;
const KBPS: RangeInclusive<u32> = 50..=500_000;
const KEYINT: RangeInclusive<u32> = 1..=100_000;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// Exactly one rate target. The helper translates these units to its backend's native controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// 0–63, lower requests higher quality.
    Crf(u8),
    /// Target in decimal kilobits per second.
    BitrateKbps(u32),
}

/// A single limited-range, planar 4:2:0 AV1 stream. The host owns audio, muxing and the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Av1Config {
    pub width: u16,
    pub height: u16,
    pub fps_num: u32,
    pub fps_den: u32,
    pub bit_depth: u8,
    /// AV1 sequence level index, or automatic when absent.
    pub level_idx: Option<u8>,
    /// H.273 primaries, transfer characteristics and matrix coefficients, in that order.
    pub color: [u8; 3],
    pub preset: u8,
    pub rate_control: RateControl,
    pub keyframe_interval: u32,
}

impl Av1Config {
    /// Map MP4 or WebM AV1 settings without changing the coded size or time base.
    ///
    /// * Output modules have no AV1 speed setting. The optional caller hint defaults to 6
    ///   on a shared 0 (slowest) to 10 (fastest) scale, independent of rate control.
    /// * Quality uses the existing 1–100 codec quality clamp and AV1 qindex curve. Round
    ///   qindex / 4 to the nearest CRF (ties up), capped at 63. This is a starting point
    ///   for backend tuning, with no guarantee of equivalent quality across encoders.
    /// * Bitrate (50–500,000 kbps) and keyframe distance (1–100,000 frames) follow the
    ///   render queue command limits. Resolve zero distance to two seconds before clamping.
    pub fn from_output(om: &OutputModule, project: &ProjectSettings, size: (u32, u32), rate: FrameRate, preset: Option<i32>) -> io::Result<Self> {
        if om.format != OutputFormat::Av1 && !(om.format == OutputFormat::WebM && om.webm_codec == WebmVideoCodec::Av1) {
            return Err(invalid("expected AV1 output"));
        }
        if om.channels == Channels::Rgba {
            return Err(invalid("external AV1 cannot preserve alpha"));
        }
        let codes = crate::encode::output_codes(project, om.channels);
        let rate_control = match om.codec.rate_control {
            RateControlMode::Quality => {
                let crf = (u16::from(om.codec.av1_qindex()) + 2) / 4;
                RateControl::Crf((crf as u8).min(MAX_CRF))
            }
            RateControlMode::Bitrate => RateControl::BitrateKbps(om.bitrate_kbps.clamp(*KBPS.start(), *KBPS.end())),
        };
        let config = Self {
            width: u16::try_from(size.0).map_err(|_| invalid("invalid AV1 width"))?,
            height: u16::try_from(size.1).map_err(|_| invalid("invalid AV1 height"))?,
            fps_num: u32::try_from(rate.num).map_err(|_| invalid("invalid frame rate numerator"))?,
            fps_den: u32::try_from(rate.den).map_err(|_| invalid("invalid frame rate denominator"))?,
            bit_depth: om.codec.profile.bit_depth(),
            level_idx: om.codec.av1_level_idx(),
            color: [codes.primaries, codes.transfer, codes.matrix],
            preset: preset.unwrap_or(6).clamp(0, i32::from(MAX_PRESET)) as u8,
            rate_control,
            keyframe_interval: om.keyint(rate.as_f64()).clamp(*KEYINT.start(), *KEYINT.end()),
        };
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> io::Result<()> {
        if self.width == 0 || self.height == 0 || self.fps_num == 0 || self.fps_den == 0 {
            return Err(invalid("AV1 size and frame rate must be positive"));
        }
        if !matches!(self.bit_depth, 8 | 10) || self.level_idx.is_some_and(|idx| idx > 23) {
            return Err(invalid("invalid AV1 depth or level"));
        }
        let valid_rate = match self.rate_control {
            RateControl::Crf(crf) => crf <= MAX_CRF,
            RateControl::BitrateKbps(kbps) => KBPS.contains(&kbps),
        };
        if !valid_rate || self.preset > MAX_PRESET || !KEYINT.contains(&self.keyframe_interval) {
            return Err(invalid("invalid AV1 rate control, preset or keyframe interval"));
        }
        Ok(())
    }
}

/// Explicit opt-in. Keep the output policy attached to the configuration up to Open.
/// Mapping WebM or a wider profile for planning does not authorize a session.
#[derive(Clone, Copy, Debug)]
pub struct Mp4Request {
    backend: Backend,
    config: Av1Config,
}

impl Mp4Request {
    pub fn new(
        backend: Backend,
        om: &OutputModule,
        fields: FieldRender,
        project: &ProjectSettings,
        size: (u32, u32),
        rate: FrameRate,
        preset: u8,
    ) -> io::Result<Self> {
        if !matches!(backend, Backend::SvtAv1 | Backend::LibAom) || om.format != OutputFormat::Av1 || om.channels != Channels::Rgb || fields != FieldRender::Off
        {
            return Err(invalid("expected progressive RGB AV1 MP4 with a software AV1 backend"));
        }
        let mut config = Av1Config::from_output(om, project, size, rate, Some(i32::from(preset)))?;
        if config.bit_depth != 8 || config.color != [1, 1, 1] || config.rate_control != RateControl::BitrateKbps(om.bitrate_kbps) {
            return Err(invalid("expected 8-bit Rec.709 at the requested target bitrate"));
        }
        let unsupported_level = om.codec.level.is_some_and(|l| !VideoCodecOptions::AV1_LEVELS.contains(&l));
        if unsupported_level || config.preset != preset || config.keyframe_interval != om.keyint(rate.as_f64()) {
            return Err(invalid("unsupported AV1 preset, keyframe interval or level"));
        }
        let adaptive = backend == Backend::SvtAv1 && std::env::var_os("EFFECTCRAFT_SVT_TIERS").is_some_and(|v| v == "1");
        config.preset = preset::workload_preset(adaptive, &config);
        Ok(Self { backend, config })
    }
}

#[cfg(test)]
fn test_config() -> Av1Config {
    Av1Config::from_output(&OutputModule::for_format(OutputFormat::Av1), &ProjectSettings::default(), (1279, 719), FrameRate::new(24, 1), None).unwrap()
}

#[cfg(test)]
mod tests {
    use effectcraft_project::render_queue::CodecProfile;

    use super::*;

    fn mapped(om: &OutputModule, preset: Option<i32>) -> Av1Config {
        Av1Config::from_output(om, &ProjectSettings::default(), (33, 17), FrameRate::new(30_000, 1001), preset).unwrap()
    }

    #[test]
    fn mp4_open_cannot_reduce_depth_or_chroma_to_fit_the_transport() {
        let om = OutputModule::for_format(OutputFormat::Av1);
        let mp4 = Mp4Request::new(Backend::LibAom, &om, FieldRender::Off, &ProjectSettings::default(), (33, 17), FrameRate::new(30_000, 1001), 6).unwrap();
        let config = mp4.config;
        let request = Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: 8, alpha: false };
        let names = ["libaom".into()];
        let open = |format| negotiate(format, &names).unwrap().open_mp4(mp4, 4);
        assert_eq!(open(request).unwrap(), Message::Open { backend: names[0].clone(), config, slots: 4 });
        assert!(open(Request { bit_depth: 10, ..request }).is_err());
        assert!(open(Request { chroma: Chroma::Yuv444, ..request }).is_err());
        let preferred = negotiate(request, &["svt-av1".into(), "libaom".into()]).unwrap();
        assert!(preferred.open_mp4(mp4, 4).is_err());
    }

    #[test]
    fn mp4_opt_in_rejects_other_outputs_and_lossy_remapping() {
        let project = ProjectSettings::default();
        let rate = FrameRate::new(24, 1);
        let request = |om: &OutputModule, fields| Mp4Request::new(Backend::LibAom, om, fields, &project, (1920, 1080), rate, 6);
        let mut om = OutputModule::for_format(OutputFormat::Av1);
        assert!(request(&om, FieldRender::UpperFirst).is_err());
        om.channels = Channels::Rgba;
        assert!(Av1Config::from_output(&om, &project, (1920, 1080), rate, None).is_err());
        assert!(request(&om, FieldRender::Off).is_err());
        om.channels = Channels::Alpha;
        assert!(request(&om, FieldRender::Off).is_err());
        om.channels = Channels::Rgb;
        om.codec.profile = CodecProfile::Main10;
        assert!(request(&om, FieldRender::Off).is_err());
        om.codec.profile = CodecProfile::Main;
        om.codec.rate_control = RateControlMode::Quality;
        assert!(request(&om, FieldRender::Off).is_err());
        om.codec.rate_control = RateControlMode::Bitrate;
        om.format = OutputFormat::WebM;
        om.webm_codec = WebmVideoCodec::Av1;
        assert!(request(&om, FieldRender::Off).is_err());
    }

    #[test]
    fn quality_clamps_at_both_ends_and_ignores_bitrate() {
        let mut om = OutputModule::for_format(OutputFormat::Av1);
        om.codec.rate_control = RateControlMode::Quality;
        om.codec.quality = 0;
        let low = mapped(&om, Some(i32::MIN));
        om.codec.quality = 1;
        om.bitrate_kbps = u32::MAX;
        assert_eq!(low, mapped(&om, Some(0)));
        om.codec.quality = u8::MAX;
        let high = mapped(&om, Some(i32::MAX));
        om.codec.quality = 100;
        assert_eq!(high, mapped(&om, Some(10)));
        let (RateControl::Crf(a), RateControl::Crf(b)) = (low.rate_control, high.rate_control) else { panic!("expected CRF") };
        assert!(a > b && a <= 63);
        assert!(low.preset < high.preset);
    }

    #[test]
    fn webm_uses_av1_controls_and_resolves_auto_at_the_export_rate() {
        let mut om = OutputModule::for_format(OutputFormat::WebM);
        om.webm_codec = WebmVideoCodec::Av1;
        om.codec.profile = CodecProfile::Main10;
        om.codec.rate_control = RateControlMode::Bitrate;
        om.bitrate_kbps = 0;
        om.keyframe_interval = 0;
        let auto = mapped(&om, None);
        assert_eq!(auto.rate_control, RateControl::BitrateKbps(50));
        assert_eq!((auto.width, auto.height, auto.bit_depth), (33, 17, 10));
        assert_eq!((auto.fps_num, auto.fps_den, auto.keyframe_interval), (30_000, 1001, 60));
        om.bitrate_kbps = u32::MAX;
        om.keyframe_interval = u32::MAX;
        let capped = mapped(&om, None);
        assert_eq!(capped.rate_control, RateControl::BitrateKbps(500_000));
        assert_eq!(capped.keyframe_interval, 100_000);
        om.bitrate_kbps = 3500;
        om.keyframe_interval = 12;
        let explicit = mapped(&om, None);
        assert_eq!((explicit.rate_control, explicit.keyframe_interval), (RateControl::BitrateKbps(3500), 12));
    }
}
