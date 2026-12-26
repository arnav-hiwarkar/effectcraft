//! Opt-in, byte-changing H.264 recipes. One decision covers the whole export,
//! including every fresh encoder opened across a gap in retained packets.

use craft_video::h264::{EncoderConfig, MotionSearchStarts, Preset};

use crate::{Fanout, Job, OutputFormat, Progress, Report, Result, cert, export_with_setup, kept};

/// The policy selected for this export, including an ordinary fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tune {
    #[default]
    Standard,
    Animation,
    StillImage,
}

impl Tune {
    /// A content hint only. Neither an equality certificate nor permission to
    /// bypass rendering, change the clock or insert a keyframe.
    pub fn classify(job: &Job<'_>) -> Self {
        if job.output.format != OutputFormat::H264 || job.options.hardware.is_some() || job.options.staged_timeline {
            return Self::Standard;
        }
        match cert::graphics_motion(job) {
            Some(true) => Self::Animation,
            Some(false) => Self::StillImage,
            None => Self::Standard,
        }
    }

    pub(crate) fn configure(self, cfg: &mut EncoderConfig) -> MotionSearchStarts {
        match self {
            Self::Standard => MotionSearchStarts::Extended,
            Self::Animation => {
                // High-variance edge blocks receive positive QP offsets.
                // Speed skips the variance pass altogether. Keep all motion
                // starts for moving layers and for cuts between cards.
                cfg.aq_strength = if cfg.preset == Preset::Speed { 0.0 } else { 0.3 };
                MotionSearchStarts::Extended
            }
            Self::StillImage => {
                // Allocate more bits to smooth areas. Avoid extra integer
                // search starts only on fixed artwork below Quality.
                cfg.aq_strength = 0.8;
                if cfg.preset == Preset::Quality { MotionSearchStarts::Extended } else { MotionSearchStarts::SeedAndNeighbour }
            }
        }
    }

    /// Neither AQ nor search policy is encoded in the sample description.
    /// The output module already keys the preset-dependent part.
    pub(crate) fn cache_tag(self) -> &'static [u8] {
        match self {
            Self::Standard => b"",
            Self::Animation => b"h264-animation-v1",
            Self::StillImage => b"h264-still-image-v1",
        }
    }
}

/// Select a built-in H.264 recipe from the scene. Unsupported scenes and
/// other formats keep the ordinary encoder. The caller controls independent
/// rate budgets exactly as in [`crate::export_even_groups_async`].
pub async fn export(job: &Job<'_>, even_groups: bool, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<(Report, Tune)> {
    export_with_reuse(job, even_groups, kept::RateReuse::Whole, progress).await
}

/// Like [`export`] with a continuous rate budget and the same disk-backed
/// history permission as [`crate::export_continuous_spill_async`].
#[cfg(not(target_arch = "wasm32"))]
pub async fn export_continuous_spill(job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<(Report, Tune)> {
    export_with_reuse(job, false, kept::RateReuse::Spill, progress).await
}

async fn export_with_reuse(job: &Job<'_>, even_groups: bool, policy: kept::RateReuse, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<(Report, Tune)> {
    let tune = Tune::classify(job);
    log::info!(target: "effectcraft_export", "H.264 scene tuning selected {tune:?}");
    let report = export_with_setup(job, progress, policy, even_groups, Fanout::default(), |cx| cx.h264_tune = tune, |_| {}).await?;
    Ok((report, tune))
}
