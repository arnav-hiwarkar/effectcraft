//! Immutable output decisions. Cache candidates, reservations and opened encoders
//! belong to execution and cannot be inferred from a timeline alone.

use effectcraft_project::{BitDepth, Comp};
use effectcraft_time::{FrameRate, Tick};

use crate::render_queue::{AlphaMode, Channels, FrameSample, OutputFormat, OutputModule, RenderSettings};
use crate::{ExportError, Job, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    IsoMovie,
    WebM,
    Gif,
    Sequence,
    Wav,
    Aiff,
}

/// Optional delivery requirements. Depth refers to the selected storage format,
/// not the information content of the source or the accuracy of a codec.
#[derive(Clone, Copy, Debug, Default)]
pub struct Requirements {
    pub exact_dimensions: bool,
    pub continuous_alpha: bool,
    pub minimum_picture_bits: u32,
}

/// A borrowed snapshot. No files are opened and no rendering or cache lookups
/// are needed. A long timeline consumes the same space as a short one.
pub struct ExportPlan<'a> {
    comp: &'a Comp,
    settings: &'a RenderSettings,
    output: &'a OutputModule,
    writer: Writer,
    frames: u64,
    requested: (u32, u32),
    coded: (u32, u32),
    depth: BitDepth,
}

impl<'a> ExportPlan<'a> {
    /// Specialize the expression host once for all workers drawing this plan.
    /// Bind to the actual render snapshot, after applying queue overrides.
    pub(crate) fn expression_graph(
        &self,
        project: &std::sync::Arc<effectcraft_project::Project>,
        id: effectcraft_project::ItemId,
        host: &dyn effectcraft_render::ExprHost,
    ) -> Option<Box<dyn effectcraft_render::ExprHost>> {
        if self.format().is_audio_only() || self.frames == 0 || !std::ptr::eq(project.comp(id)?, self.comp) {
            return None;
        }
        host.for_export(project, id)
    }

    /// Inspect a job without selecting a runtime device. Render overrides to
    /// layer switches do not change the output clock or geometry.
    pub fn compile(job: &'a Job<'_>) -> Result<Self> {
        let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
        let depth = job.settings.color_depth.resolve(job.project.settings.bit_depth);
        let plan = Self::resolve(comp, job.settings, job.output, depth);
        plan.validate_channels()?;
        Ok(plan)
    }

    /// Validate before any writer opens, even for direct jobs without a queue
    /// or a hardware provider. A matte is a picture, not an extra channel.
    pub(crate) fn validate_channels(&self) -> Result<()> {
        if cfg!(target_arch = "wasm32") && self.format() == OutputFormat::PngLibdeflateSequence {
            return Err(ExportError::Unsupported("PNG with libdeflate requires a native build".into()));
        }
        if self.format().straight_alpha_only() && self.output.channels == Channels::Rgba && self.output.alpha_mode != AlphaMode::Straight {
            return Err(ExportError::Unsupported(format!("{} requires straight alpha", self.format().label())));
        }
        if !self.format().is_audio_only() && self.output.channels == Channels::Rgba && !self.output.supports_alpha() {
            let name = if self.format() == OutputFormat::WebM { "AV1 WebM" } else { self.format().label() };
            return Err(ExportError::Unsupported(format!("{name} cannot preserve an alpha channel")));
        }
        Ok(())
    }

    pub(crate) fn resolve(comp: &'a Comp, settings: &'a RenderSettings, output: &'a OutputModule, depth: BitDepth) -> Self {
        use OutputFormat as F;
        let writer = match output.format {
            F::H264 | F::Hevc | F::Av1 | F::ProRes | F::Uncompressed => Writer::IsoMovie,
            F::WebM => Writer::WebM,
            F::Gif => Writer::Gif,
            F::Wav => Writer::Wav,
            F::Aiff => Writer::Aiff,
            F::PngSequence
            | F::PngLibdeflateSequence
            | F::QoiSequence
            | F::JxlSequence
            | F::JpegSequence
            | F::TiffSequence
            | F::TargaSequence
            | F::ExrSequence => Writer::Sequence,
        };
        let (w, h) = settings.output_size(comp);
        let requested = output.frame_size(w, h, settings.effective_scale(comp));
        let coded = output.format.coded_size(requested.0, requested.1);
        Self { comp, settings, output, writer, frames: settings.frame_count(comp), requested, coded, depth }
    }

    pub fn writer(&self) -> Writer {
        self.writer
    }

    pub fn format(&self) -> OutputFormat {
        self.output.format
    }

    /// The progress clock includes timeline frames for an audio-only job.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub(crate) fn hevc_base_qp(&self) -> Option<u8> {
        (self.format() == OutputFormat::Hevc && self.output.codec.rate_control == crate::render_queue::RateControlMode::Quality)
            .then(|| self.output.codec.hevc_qp())
    }

    pub fn span(&self) -> (Tick, Tick) {
        self.settings.span(self.comp)
    }

    pub fn rate(&self) -> FrameRate {
        self.settings.rate(self.comp)
    }

    /// Includes field dominance and pulldown. There are no pictures in audio files.
    pub fn sample(&self, index: u64) -> Option<FrameSample> {
        (index < self.frames && !self.format().is_audio_only()).then(|| self.settings.sample(self.comp, index))
    }

    pub fn requested_size(&self) -> (u32, u32) {
        self.requested
    }

    pub fn coded_size(&self) -> (u32, u32) {
        self.coded
    }

    pub fn render_depth(&self) -> BitDepth {
        self.depth
    }

    /// Bits per colour channel, or per audio sample for an audio-only output.
    pub fn storage_bits(&self) -> u32 {
        self.output.output_bits()
    }

    /// Refuse an explicit storage constraint before submitting the same borrowed job.
    /// A matte is a picture of opacity, and GIF has only binary transparency.
    pub fn require(&self, request: Requirements) -> Result<()> {
        let audio = self.format().is_audio_only();
        if request.exact_dimensions && (audio || self.requested != self.coded) {
            return Err(ExportError::Unsupported("The selected format cannot deliver the requested picture dimensions".into()));
        }
        if request.continuous_alpha && (self.output.channels != Channels::Rgba || !self.output.supports_alpha() || self.format() == OutputFormat::Gif) {
            return Err(ExportError::Unsupported("The selected output cannot store continuous alpha".into()));
        }
        if request.minimum_picture_bits > 0 && (audio || self.storage_bits() < request.minimum_picture_bits) {
            return Err(ExportError::Unsupported("The selected output cannot store the requested picture depth".into()));
        }
        Ok(())
    }
}
