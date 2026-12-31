//! Frame delivery estimates. A receipt explains format choices before any device
//! opens. Segment boundaries are scheduling candidates, never evidence of a
//! keyframe, a cache hit or an independently decodable bitstream.

use std::fmt::Write as _;

use effectcraft_project::render_queue::{Channels, OutputFormat};

/// Suggested colour representation. Channel requirements travel separately,
/// including the alpha plane of a 4:4:4:4 delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Currency {
    Rgba8,
    Rgba16,
    RgbaF32,
    Yuv420p8,
    Yuv420p10,
    Yuv422p10,
    Yuv444p12,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportRequest {
    pub format: OutputFormat,
    pub channels: Channels,
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    pub source_bit_depth: u8,
    pub want_alpha: bool,
    pub platform: Platform,
    pub hw_encode: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub index: u32,
    pub start_frame: u64,
    pub frame_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub choice: String,
    pub reason: String,
}

impl Decision {
    fn new(choice: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { choice: choice.into(), reason: reason.into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Receipt {
    pub chosen: Vec<Decision>,
    pub rejected: Vec<Decision>,
}

impl Receipt {
    pub fn explain(&self) -> String {
        let mut text = String::new();
        for (heading, decisions) in [("chosen", &self.chosen), ("rejected", &self.rejected)] {
            text.push_str(heading);
            text.push('\n');
            for decision in decisions {
                let _ = writeln!(text, "  {} — {}", decision.choice, decision.reason);
            }
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryPlan {
    pub format: OutputFormat,
    pub channels: Channels,
    pub width: u32,
    pub height: u32,
    pub currency: Currency,
    pub segments: Segments,
    pub receipt: Receipt,
    /// Diagnostic fingerprint of this delivery shape. Never a content or cache key.
    pub hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct Refusal {
    pub reason: String,
    pub receipt: Receipt,
}

fn refusal(format: OutputFormat, reason: impl Into<String>, alternatives: &[&str]) -> Refusal {
    let reason = reason.into();
    let mut rejected = vec![Decision::new(format.label(), reason.clone())];
    for &choice in alternatives {
        rejected.push(Decision::new(choice, "Changing the requested format requires an explicit choice"));
    }
    Refusal { reason, receipt: Receipt { chosen: Vec::new(), rejected } }
}

fn negotiate(req: &ExportRequest, alpha: bool) -> Result<Currency, Refusal> {
    use OutputFormat as F;
    let depth = req.source_bit_depth;
    let format = req.format;
    if matches!(format, F::Wav | F::Aiff) {
        return Err(refusal(format, "Audio-only formats cannot encode frames", &[]));
    }
    if alpha && matches!(format, F::H264 | F::Hevc | F::Av1 | F::JpegSequence | F::Gif) {
        return Err(refusal(format, format!("{} cannot preserve full alpha", format.label()), &["ProRes 4444", "WebM", "PNG", "OpenEXR"]));
    }
    if alpha && format == F::WebM && depth > 8 {
        return Err(refusal(format, "WebM alpha requires 8-bit VP9", &["PNG", "OpenEXR"]));
    }
    if !format.bit_depths().iter().any(|&bits| bits >= u32::from(depth)) {
        let alternatives: &[&str] = match depth {
            ..=10 if !alpha => &["HEVC", "AV1", "ProRes", "OpenEXR"],
            ..=12 => &["ProRes 4444", "OpenEXR"],
            13..=32 => &["OpenEXR"],
            _ => &[],
        };
        return Err(refusal(format, format!("{} cannot preserve {depth}-bit colour", format.label()), alternatives));
    }
    Ok(match format {
        F::ExrSequence => Currency::RgbaF32,
        F::ProRes if alpha || depth > 10 => Currency::Yuv444p12,
        F::ProRes => Currency::Yuv422p10,
        F::Hevc | F::Av1 | F::WebM if depth > 8 => Currency::Yuv420p10,
        F::WebM if alpha => Currency::Rgba8,
        F::H264 | F::Hevc | F::Av1 | F::WebM => Currency::Yuv420p8,
        F::PngSequence | F::TiffSequence if depth > 8 => Currency::Rgba16,
        _ => Currency::Rgba8,
    })
}

// Standalone requests have no project clock. A compiled job supplies its own interval.
const GOP_FRAMES: u32 = 120;

/// Uniform scheduling ranges in constant space, including a partial final range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segments {
    frames: u64,
    interval: u32,
    count: u32,
}

impl Segments {
    fn new(frames: u64, interval: u32) -> Result<Self, &'static str> {
        if interval == 0 {
            return Err("The scheduling interval must be positive");
        }
        let count = u32::try_from(frames.div_ceil(u64::from(interval))).map_err(|_| "Too many export segments")?;
        Ok(Self { frames, interval, count })
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = Segment> + DoubleEndedIterator + '_ {
        let interval = u64::from(self.interval);
        (0..self.count).map(move |index| {
            let start_frame = u64::from(index) * interval;
            Segment { index, start_frame, frame_count: interval.min(self.frames - start_frame) }
        })
    }
}

impl DeliveryPlan {
    // FNV-1a over fixed-width, little-endian fields. Exclude receipt wording.
    fn fingerprint(&self, req: &ExportRequest, hardware: bool) -> u64 {
        let mut hash = 0xcbf29ce484222325_u64;
        let mut feed = |bytes: &[u8]| {
            for &byte in bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
        };
        feed(&[self.format as u8, self.channels as u8, self.currency as u8, req.source_bit_depth, u8::from(hardware)]);
        for side in [req.width, req.height, self.width, self.height] {
            feed(&side.to_le_bytes());
        }
        // The uniform grid is fully defined by these two fields, even for
        // timelines too long to enumerate in a preflight request.
        feed(&self.segments.frames.to_le_bytes());
        feed(&self.segments.interval.to_le_bytes());
        hash
    }
}

/// Estimate delivery without a project clock, using 120-picture scheduling
/// windows. For an existing job use [`super::ExportPlan::delivery`] instead.
pub fn compile(req: &ExportRequest) -> Result<DeliveryPlan, Refusal> {
    compile_grid(req, GOP_FRAMES)
}

fn compile_grid(req: &ExportRequest, interval: u32) -> Result<DeliveryPlan, Refusal> {
    let refuse = |reason: String| refusal(req.format, reason, &[]);
    if req.width == 0 || req.height == 0 || req.frames == 0 || req.source_bit_depth == 0 {
        return Err(refuse("Width, height, frame count and source bit depth must be positive".into()));
    }
    if req.want_alpha && req.channels == Channels::Alpha {
        return Err(refuse("An opaque matte cannot also carry a separate alpha channel".into()));
    }
    let alpha = req.want_alpha || req.channels == Channels::Rgba;
    let currency = negotiate(req, alpha)?;
    let segments = Segments::new(req.frames, interval).map_err(|reason| refuse(reason.into()))?;
    let channels = if alpha { Channels::Rgba } else { req.channels };
    let mut receipt = Receipt::default();
    receipt.chosen.push(Decision::new(format!("{:?} {currency:?}", req.format), format!("{}-bit picture, {}", req.source_bit_depth, channels.label())));
    let hardware = req.hw_encode && matches!(req.format, OutputFormat::H264 | OutputFormat::Hevc) && channels == Channels::Rgb;
    if hardware {
        receipt.chosen.push(Decision::new("hardware candidate", "Requires a successful probe and matching session"));
    } else if req.hw_encode {
        let reason = if req.format == OutputFormat::Av1 && req.platform == Platform::MacOs {
            "hw av1 on macOS unavailable through the current helper protocol"
        } else {
            "No hardware route for the requested format and channels"
        };
        receipt.rejected.push(Decision::new("hardware", reason));
        receipt.chosen.push(Decision::new("software", "Preserve the requested format and channels"));
    }
    let (width, height) = req.format.coded_size(req.width, req.height);
    for (axis, side, adjusted) in [("width", req.width, width), ("height", req.height, height)] {
        if side != adjusted {
            let action = if adjusted < side { "crop" } else { "pad" };
            receipt.chosen.push(Decision::new(format!("{action} {axis} from {side} to {adjusted}"), "The selected writer requires even dimensions"));
        }
    }
    let mut plan = DeliveryPlan { format: req.format, channels, width, height, currency, segments, receipt, hash: 0 };
    plan.hash = plan.fingerprint(req, hardware);
    Ok(plan)
}

impl super::ExportPlan<'_> {
    /// Describe the selected picture storage and clock without changing the
    /// job. Use [`Self::require`] separately for minimum delivery requirements.
    pub fn delivery(&self) -> Result<DeliveryPlan, Refusal> {
        let (width, height) = self.requested_size();
        let req = ExportRequest {
            format: self.format(),
            channels: self.output.channels,
            width,
            height,
            frames: self.frames(),
            source_bit_depth: self.storage_bits() as u8,
            want_alpha: false,
            platform: Platform::Other,
            hw_encode: false,
        };
        let interval = match req.format {
            OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => self.output.keyint(self.rate().as_f64()),
            _ => 1,
        };
        compile_grid(&req, interval)
    }
}

#[cfg(test)]
mod tests {
    use super::{ExportRequest, Platform, Refusal, compile};
    use effectcraft_project::render_queue::{Channels, OutputFormat};

    fn request() -> ExportRequest {
        ExportRequest {
            format: OutputFormat::H264,
            channels: Channels::Rgb,
            width: 1920,
            height: 1080,
            frames: 301,
            source_bit_depth: 8,
            want_alpha: false,
            platform: Platform::Linux,
            hw_encode: false,
        }
    }

    #[test]
    fn h264_refuses_both_alpha_requests() {
        for (channels, want_alpha) in [(Channels::Rgba, false), (Channels::Rgb, true)] {
            let result = compile(&ExportRequest { channels, want_alpha, ..request() });
            assert!(matches!(result, Err(err) if err.reason.contains("alpha") && err.receipt.explain().contains("PNG")));
        }
    }

    #[test]
    fn h264_refuses_precision_loss() {
        let result = compile(&ExportRequest { source_bit_depth: 10, ..request() });
        assert!(matches!(result, Err(err) if err.reason.contains("10-bit") && err.receipt.explain().contains("HEVC")));
    }

    #[test]
    fn mac_av1_explains_both_paths() -> Result<(), Refusal> {
        let plan = compile(&ExportRequest { format: OutputFormat::Av1, platform: Platform::MacOs, hw_encode: true, ..request() })?;
        let explanation = plan.receipt.explain();
        assert!(explanation.contains("chosen") && explanation.contains("software"));
        assert!(explanation.contains("rejected") && explanation.contains("hw av1 on macOS unavailable"));
        Ok(())
    }

    #[test]
    fn crops_odd_sides_and_pads_single_pixels() -> Result<(), Refusal> {
        let req = ExportRequest { width: 1919, height: 1, ..request() };
        let plan = compile(&req)?;
        assert_eq!(plan.width + 1, req.width);
        assert_eq!(plan.height, req.height + 1);
        let explanation = plan.receipt.explain();
        assert!(explanation.contains("crop") && explanation.contains("pad"));
        Ok(())
    }

    #[test]
    fn hash_is_repeatable_and_tracks_tail_length() -> Result<(), Refusal> {
        let mut req = request();
        let hash = compile(&req)?.hash;
        assert_eq!(hash, compile(&req)?.hash);
        req.frames += 1;
        assert_ne!(hash, compile(&req)?.hash);
        Ok(())
    }

    #[test]
    fn segments_cover_every_frame_once() -> Result<(), Refusal> {
        let req = request();
        let segments = compile(&req)?.segments;
        assert!(segments.len() > 1);
        let mut next = 0;
        for (index, segment) in segments.iter().enumerate() {
            assert_eq!(segment.index as usize, index);
            assert_eq!(segment.start_frame, next);
            assert!((1..=u64::from(super::GOP_FRAMES)).contains(&segment.frame_count));
            next += segment.frame_count;
        }
        assert_eq!(next, req.frames);
        Ok(())
    }

    #[test]
    fn a_matte_is_never_silently_promoted_to_rgba() {
        let req = ExportRequest { format: OutputFormat::PngSequence, channels: Channels::Alpha, want_alpha: true, ..request() };
        assert!(compile(&req).is_err());
    }

    #[test]
    fn odd_av1_and_webm_keep_their_visible_edges() -> Result<(), Refusal> {
        for format in [OutputFormat::Av1, OutputFormat::WebM] {
            let req = ExportRequest { format, width: 641, height: 359, ..request() };
            let plan = compile(&req)?;
            assert_eq!((plan.width, plan.height), (req.width, req.height));
        }
        Ok(())
    }

    #[test]
    fn long_grid_can_seek_the_tail_without_materializing_earlier_ranges() -> Result<(), Refusal> {
        let req = ExportRequest { frames: u64::from(u32::MAX) * u64::from(super::GOP_FRAMES) - 1, ..request() };
        let plan = compile(&req)?;
        let tail = plan.segments.iter().next_back().unwrap();
        assert_eq!(tail.start_frame + tail.frame_count, req.frames);
        assert!(compile(&ExportRequest { frames: u64::MAX, ..req }).is_err());
        Ok(())
    }
}
