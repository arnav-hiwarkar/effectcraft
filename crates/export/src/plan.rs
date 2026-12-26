//! TESSERA P6: deterministic frame export planning, independent of encoder execution.

use effectcraft_project::render_queue::{Channels, OutputFormat};

/// Frame representation shared by rendering, conversion and encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Currency {
    Rgba8,
    Rgba16,
    RgbaF32,
    Yuv420p8,
    Yuv420p10,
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
                text.push_str(&format!("  {} — {}\n", decision.choice, decision.reason));
            }
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPlan {
    pub format: OutputFormat,
    pub channels: Channels,
    pub width: u32,
    pub height: u32,
    pub currency: Currency,
    pub segments: Vec<Segment>,
    pub receipt: Receipt,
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
            ..=32 => &["OpenEXR"],
            _ => &[],
        };
        return Err(refusal(format, format!("{} cannot preserve {depth}-bit colour", format.label()), alternatives));
    }
    Ok(match format {
        F::ExrSequence => Currency::RgbaF32,
        F::ProRes if alpha || depth > 10 => Currency::Yuv444p12,
        F::ProRes | F::Hevc | F::Av1 | F::WebM if depth > 8 => Currency::Yuv420p10,
        F::WebM if alpha => Currency::Rgba8,
        F::H264 | F::Hevc | F::Av1 | F::WebM | F::ProRes => Currency::Yuv420p8,
        F::PngSequence | F::TiffSequence if depth > 8 => Currency::Rgba16,
        _ => Currency::Rgba8,
    })
}

fn even(side: u32, axis: &str, receipt: &mut Receipt) -> u32 {
    if side.is_multiple_of(2) {
        return side;
    }
    let (action, adjusted) = if side == 1 { ("pad", 2) } else { ("crop", side - 1) };
    receipt.chosen.push(Decision::new(format!("{action} {axis} from {side} to {adjusted}"), "4:2:0 requires even dimensions"));
    adjusted
}

// One closed GOP per segment, with a possibly shorter final GOP.
const GOP_FRAMES: u64 = 120;

fn split(frames: u64) -> Result<Vec<Segment>, String> {
    let count = u32::try_from(frames.div_ceil(GOP_FRAMES)).map_err(|_| "Too many export segments")?;
    let mut segments = Vec::new();
    segments.try_reserve_exact(count as usize).map_err(|_| "Cannot allocate export segments")?;
    for index in 0..count {
        let start_frame = u64::from(index) * GOP_FRAMES;
        segments.push(Segment { index, start_frame, frame_count: GOP_FRAMES.min(frames - start_frame) });
    }
    Ok(segments)
}

impl ExportPlan {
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
        for segment in &self.segments {
            feed(&segment.index.to_le_bytes());
            feed(&segment.start_frame.to_le_bytes());
            feed(&segment.frame_count.to_le_bytes());
        }
        hash
    }
}

/// Negotiate a complete frame plan without probing the host or invoking an encoder.
pub fn compile(req: &ExportRequest) -> Result<ExportPlan, Refusal> {
    let refuse = |reason: String| refusal(req.format, reason, &[]);
    if req.width == 0 || req.height == 0 || req.frames == 0 || req.source_bit_depth == 0 {
        return Err(refuse("Width, height, frame count and source bit depth must be positive".into()));
    }
    let alpha = req.want_alpha || req.channels == Channels::Rgba;
    let currency = negotiate(req, alpha)?;
    let segments = split(req.frames).map_err(refuse)?;
    let channels = if alpha { Channels::Rgba } else { req.channels };
    let mut receipt = Receipt::default();
    receipt.chosen.push(Decision::new(format!("{:?} {currency:?}", req.format), format!("{}-bit source, {}", req.source_bit_depth, channels.label())));
    let fallback = req.hw_encode && req.format == OutputFormat::Av1 && req.platform == Platform::MacOs;
    let hardware = req.hw_encode && !fallback;
    if fallback {
        receipt.rejected.push(Decision::new("hardware", "hw av1 on macOS unavailable"));
        receipt.chosen.push(Decision::new("software", "Preserves AV1 output"));
    } else {
        receipt.chosen.push(Decision::new(if hardware { "hardware" } else { "software" }, "Requested encoder path"));
    }
    let (mut width, mut height) = (req.width, req.height);
    if matches!(req.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM) {
        width = even(width, "width", &mut receipt);
        height = even(height, "height", &mut receipt);
    }
    let mut plan = ExportPlan { format: req.format, channels, width, height, currency, segments, receipt, hash: 0 };
    plan.hash = plan.fingerprint(req, hardware);
    Ok(plan)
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
            assert!((1..=super::GOP_FRAMES).contains(&segment.frame_count));
            next += segment.frame_count;
        }
        assert_eq!(next, req.frames);
        Ok(())
    }
}
