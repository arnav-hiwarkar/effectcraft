//! H.264, HEVC and AV1 through an encoder outside this crate (video hardware or an installed
//! software encoder), through a hook the host implements: this crate builds for the
//! web and starts no processes.
//!
//! Each candidate is asked for the whole request before the first frame. Only optional requests
//! can fall back to the built-in encoder, with a reason in the log. After the first frame there
//! is no way back: a failure ends the export, so one movie never holds packets of both. Nothing the
//! hardware side returns is trusted: its configuration must show the picture that was asked for, and
//! each sample is checked before it is written ([`Samples`]).

mod b1;
mod headers;
mod hevc_order;
mod obu;
pub use obu::ReorderedAv1;
mod patch;
mod planar;
mod screen;
pub(crate) use headers::assembly_avc;
pub(crate) use obu::next as next_obu;

pub use hevc_order::HevcOrder;
pub use planar::{SharedI420, WeakI420};

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use craft_media::bitstream::unescape_rbsp;
use craft_media::isobmff::{Av1Config, AvcConfig, CodecConfig, FourCc, HevcConfig, HevcNalArray, HevcSps, SampleEntry};
use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{Channels, FieldRender, H264Preset, OutputFormat, RateControlMode};
use effectcraft_raster::yuv::surface::Format as SurfaceFormat;
use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};
use effectcraft_render::color::PxRect;
use effectcraft_time::FrameRate;

use self::headers::{Headers, Readback};
use crate::encode::priors::{Confidence, Priors, SolidPrior, Transition};
use crate::encode::{ByteSurface, Codes, Input, PackedComparison, Packet, Pixels, VideoEncoder, planes_mismatch, tag_nclx_limited};
use crate::{Cx, ExportError, Result};

/// The most frames an encoder may be apart from presentation order.
const MAX_REORDER: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareCodec {
    /// High profile.
    H264,
    /// Main profile, Main tier.
    Hevc,
    /// Main profile.
    Av1,
}

/// Whether an external encoder can be asked for movies of `format`.
pub(crate) fn takes(format: OutputFormat) -> bool {
    matches!(format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
}

/// Progressive limited 4:2:0. Quality intent must be explicitly acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareRequest {
    pub codec: HardwareCodec,
    pub bit_depth: u8,
    /// HEVC or AV1 quality (1..=100). None for a bitrate request.
    pub quality: Option<u8>,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    /// Numerator and denominator; packet times are in 1 / `rate[0]` seconds.
    pub rate: [u32; 2],
    pub bitrate_kbps: u32,
    pub keyint: u32,
    /// ITU-T H.273 code points.
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
}

impl HardwareRequest {
    /// A host with multiple candidates can discard an unusable session while it still
    /// has alternatives. Export independently validates the selected job at the boundary.
    pub fn validate_configuration(&self, config: &[u8], reorder: u32) -> std::result::Result<(), String> {
        self.configuration(config, reorder, false).map(drop)
    }

    /// Quantiser requested by the explicit offline SVT pipe, in CRF units.
    pub fn offline_av1_crf(&self) -> Option<u8> {
        use effectcraft_project::render_queue::VideoCodecOptions;
        let quality = self.quality.filter(|q| (1..=100).contains(q))?;
        let index = VideoCodecOptions { quality, ..Default::default() }.av1_qindex();
        (self.codec == HardwareCodec::Av1 && self.bit_depth == 8).then_some(((u16::from(index) + 2) / 4).clamp(1, 63) as u8)
    }

    /// The host and admission validator must agree on the full trial.
    pub fn reordered_av1_trial(self) -> std::result::Result<Self, String> {
        let movie = self;
        if movie.codec != HardwareCodec::Av1 || movie.frames < 33 || !(33..=100_000).contains(&movie.keyint) || movie.rate.contains(&0) {
            return Err("reordered AV1 needs a key and two complete 16-frame groups".into());
        }
        if movie.frames <= u64::from(movie.keyint) {
            return Ok(HardwareRequest { frames: movie.frames.min(65), ..movie });
        }
        let keyint = movie.keyint.min(64);
        Ok(HardwareRequest { frames: u64::from(keyint) + 1, keyint, ..movie })
    }

    /// Use the same HEVC luma QP as the built-in encoder. A bitrate
    /// request has no such target, even if a quality slider is populated.
    pub fn hevc_cqp(&self) -> Option<u8> {
        use effectcraft_project::render_queue::VideoCodecOptions;
        let quality = self.quality.filter(|q| (1..=100).contains(q))?;
        (self.codec == HardwareCodec::Hevc).then(|| VideoCodecOptions { quality, ..Default::default() }.hevc_qp())
    }

    /// Check the actual disposable IDR, P and forced IDR from this session
    /// against the same configuration and QP policy as the movie.
    pub fn validate_cqp_probe(&self, config: &[u8], probe: &[Vec<u8>; 3]) -> std::result::Result<(), String> {
        let qp = self.hevc_cqp().ok_or("expected an HEVC quality request")?;
        let (_, headers) = self.configuration(config, 0, false)?;
        let mut readback = Readback::default();
        for (sample, idr) in probe.iter().zip([true, false, true]) {
            if picture(self.codec, sample)? != idr {
                return Err("missing IDR or P picture in fixed-QP probe".into());
            }
            headers.validate(sample, &mut readback, Some(qp))?;
        }
        Ok(())
    }

    /// Software quality admission requires an actual independent IDR from
    /// the same recipe. The normal sample checks repeat this on live output.
    pub fn validate_intra_qp(&self, config: &[u8], idr: &[u8]) -> std::result::Result<(), String> {
        let qp = self.hevc_cqp().ok_or("expected an HEVC quality request")?;
        if self.bit_depth != 8 || self.keyint != 1 || !picture(self.codec, idr)? {
            return Err("expected an 8-bit all-intra HEVC probe".into());
        }
        let (_, headers) = self.configuration(config, 0, false)?;
        headers.validate(idr, &mut Readback::default(), Some(qp))
    }

    /// The `av1C` record of a stream that starts with `key_sample`, checked against this request.
    pub fn av1_configuration(&self, key_sample: &[u8]) -> std::result::Result<Vec<u8>, String> {
        obu::configuration(key_sample, self, false).map(|c| c.to_bytes())
    }

    /// Check all trial pictures against the requested aperture before opening
    /// the live pipe. Only explicitly scaled recipes supply a denominator.
    /// Returns the MP4 configuration and the horizontal coding grid width.
    pub fn av1_trial<'a>(
        &self,
        mut samples: impl Iterator<Item = &'a [u8]>,
        grain: bool,
        fixed_denom: Option<u8>,
    ) -> std::result::Result<(Vec<u8>, u32), String> {
        let first = samples.next().ok_or("missing AV1 trial")?;
        if !obu::picture(first)? {
            return Err("expected an AV1 trial starting with a key".into());
        }
        let denom = match fixed_denom {
            None => 8,
            Some(d @ 9..=16) => d,
            Some(_) => return Err("expected a fixed AV1 denominator in 9..16".into()),
        };
        let c = obu::configured(first, self, grain, denom)?;
        let geometry = obu::geometry::Geometry::new(&c.config_obus, (self.width, self.height), denom)?;
        geometry.sample(first)?;
        for sample in samples {
            obu::picture(sample)?;
            obu::validate(&c.config_obus, sample)?;
            geometry.sample(sample)?;
        }
        Ok((c.to_bytes(), obu::geometry::coded_width(self.width, denom)?))
    }

    /// For an explicitly selected software denoise and synthesis trial only.
    /// Require the sequence flag. Individual frames may still omit grain.
    pub fn av1_grain_configuration(&self, key_sample: &[u8]) -> std::result::Result<Vec<u8>, String> {
        obu::configuration(key_sample, self, true).map(|c| c.to_bytes())
    }

    /// The `hvcC` record for these parameter sets (NAL units without start codes), checked against
    /// this request.
    pub fn hevc_configuration(&self, vps: &[u8], sps: &[u8], pps: &[u8]) -> std::result::Result<Vec<u8>, String> {
        let body = sps.split_at_checked(2).map(|(_, body)| unescape_rbsp(body));
        // sps_video_parameter_set_id, layers and nesting, then the 12 bytes of profile, tier and level.
        let ptl: [u8; 12] = body.as_deref().and_then(|b| b.get(1..13)).and_then(|b| b.try_into().ok()).ok_or("its SPS is too short")?;
        let [head, c0, c1, c2, c3, constraints @ .., level] = ptl;
        let array = |nal_type, nal: &[u8]| HevcNalArray { completeness: true, nal_type, nalus: vec![nal.to_vec()] };
        let config = HevcConfig {
            general_profile_space: head >> 6,
            general_tier_flag: head & 0x20 != 0,
            general_profile_idc: head & 0x1f,
            general_profile_compatibility_flags: u32::from_be_bytes([c0, c1, c2, c3]),
            general_constraint_indicator_flags: constraints.iter().fold(0, |all, &b| all << 8 | u64::from(b)),
            general_level_idc: level,
            chroma_format_idc: 1,
            bit_depth_luma: self.bit_depth,
            bit_depth_chroma: self.bit_depth,
            num_temporal_layers: 1,
            temporal_id_nested: true,
            length_size: 4,
            arrays: vec![array(32, vps), array(33, sps), array(34, pps)],
            ..Default::default()
        }
        .to_bytes();
        self.validate_configuration(&config, 0).map(|()| config)
    }

    /// Require WPP alone (None) or one uniform tile grid without WPP.
    /// Check every selectable PPS, including any unused by the trial's IDR.
    pub fn validate_hevc_parallelism(&self, config: &[u8], tiles: Option<[u32; 2]>) -> std::result::Result<(), String> {
        let (_, headers) = self.configuration(config, 0, false)?;
        let Headers::Hevc { sps, sets } = headers else { return Err("expected HEVC".into()) };
        if sps.ctb_size() != 64 || sps.max_num_reorder != 0 {
            return Err("expected 64-sample HEVC coding tree units and no reordering".into());
        }
        for pps in sets.values() {
            let matches = match tiles {
                None => pps.entropy_coding_sync && !pps.tiles_enabled,
                Some(grid) => pps.tiles_enabled && !pps.entropy_coding_sync && pps.uniform_spacing && grid == [pps.num_tile_columns, pps.num_tile_rows],
            };
            if !matches {
                return Err("the HEVC parameter sets do not signal the requested parallel layout".into());
            }
        }
        Ok(())
    }

    fn configuration(&self, config: &[u8], reorder: u32, grain: bool) -> std::result::Result<(SampleEntry, Headers), String> {
        // A sample's time offset is at most two such leads, and MP4 has 31 bits for it.
        let lead = u64::from(reorder) * u64::from(self.rate[1]);
        if reorder > MAX_REORDER || lead > i32::MAX as u64 / 2 {
            return Err(format!("it reorders {reorder} frames"));
        }
        if grain && (self.codec != HardwareCodec::Av1 || reorder != 0) {
            return Err("film grain requires a low-delay AV1 stream".into());
        }
        sample_entry(config, self, grain, 8)
    }
}

/// One MP4 sample: NAL units with 4-byte lengths, or AV1 units without a temporal delimiter. `pts` and `dts` are in 1 / `rate[0]` seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwarePacket {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareRefusal {
    /// Optional requests may fall back with this reason. Strict requests fail.
    Declined(String),
    /// The user stopped the export meanwhile.
    Stopped,
}

pub trait HardwareVideo: Send + Sync {
    /// A strict operator request excludes built-in writers and cached software
    /// movies, even when the provider also advertises history preferences.
    fn requires_hardware_api(&self) -> bool {
        false
    }

    /// Only automatic selection may prefer an already complete built-in
    /// movie before opening a provider. Requires fallback_history permission.
    /// Explicit choices always open first.
    fn prefer_complete_history(&self) -> bool {
        false
    }

    /// Only planar AV1 adapters with independent ceil-sized chroma strides.
    fn accepts_odd_av1(&self) -> bool {
        false
    }

    /// Permit strict file exports to reuse built-in video after open declines.
    /// Bitrate streams stay whole. Constant-quality HEVC and AV1 may reuse
    /// independent groups. An accepted session stays isolated.
    fn fallback_history(&self) -> bool {
        false
    }

    /// Query the scene only if a provider can use it. The graphics hint
    /// describes likely flat colours, never frame equality or actual pixels.
    fn open_with_scene_hints<'a>(
        &'a self,
        request: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(std::time::Duration) -> bool,
        tail: &dyn Fn(std::time::Duration) -> u64,
        _screen_graphics: &dyn Fn() -> bool,
    ) -> std::result::Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_picture_hints(request, stop, one_picture, tail)
    }

    /// Ask about identical picture keys only for providers that can use
    /// them. This hint never replaces checking the actual input pictures.
    fn open_with_hold_hint<'a>(
        &'a self,
        request: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        _one_picture: &dyn Fn(std::time::Duration) -> bool,
    ) -> std::result::Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open(request, stop)
    }

    /// A provider able to stop raw writes after a changing intro can
    /// request the bounded final run length, including its real anchor.
    /// Zero means no usable hint. Every movie submission still occurs.
    fn open_with_picture_hints<'a>(
        &'a self,
        request: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(std::time::Duration) -> bool,
        _tail: &dyn Fn(std::time::Duration) -> u64,
    ) -> std::result::Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_hold_hint(request, stop, one_picture)
    }

    /// Take the whole request or refuse it. `stop` is the export's stop request; every wait here and
    /// in the job must watch it.
    fn open<'a>(&'a self, request: &HardwareRequest, stop: Option<&'a AtomicBool>) -> std::result::Result<Box<dyn HardwareJob + 'a>, HardwareRefusal>;
}

/// An encode job. Dropping it before [`HardwareJob::finish`] ends it at once.
pub trait HardwareJob: Send {
    /// Only evidence checked against this open. Advertising an API is insufficient.
    fn encoder_probe(&self) -> Option<crate::render_queue::EncoderProbe> {
        None
    }

    /// Start the session with one picture while rendering the next batch.
    /// Honoured only when a separate render budget was admitted.
    fn prefers_early_submit(&self) -> bool {
        false
    }
    /// For the render log, e.g. "VA-API (Intel Iris Xe Graphics), helper 0.1.0".
    fn description(&self) -> String;
    /// Optional provider-reported waits for the completed stream.
    fn backpressure(&self) -> Option<&str> {
        None
    }
    /// Whether the encoder itself says that this job runs on video hardware.
    fn on_hardware(&self) -> bool;
    /// An external bridge can force an encoder API and check packets while
    /// lacking vendor readback of the implementation that ran the session.
    fn uses_hardware_api(&self) -> bool {
        self.on_hardware()
    }
    /// After a submit error, can the provider prove that no frame request
    /// ever reached this session? A lost reply or uncertain write cannot
    /// establish this. The default keeps any submission failure terminal.
    fn no_input_dispatched(&self) -> bool {
        false
    }
    /// Completed disposable trial and requested CRF. Transfer the checked
    /// sequence and geometry once, without retaining the trial payloads.
    fn take_offline_av1_trial(&mut self) -> Option<(u8, Box<ReorderedAv1>)> {
        None
    }

    /// True only for an explicit software recipe requiring grain signaling.
    /// Never infer this permission from the encoder's bytes.
    fn av1_film_grain(&self) -> bool {
        false
    }
    /// Denoise control requested from measured scene noise, available after
    /// submission. Neither per-frame grain syntax nor a quality readback.
    fn av1_scene_grain_level(&self) -> Option<u8> {
        None
    }
    /// Explicit fixed horizontal AV1 coding scale, never inferred from output.
    fn av1_superres_denom(&self) -> Option<u8> {
        None
    }
    /// A provider-specific scale label and a confirmed control value in thousandths.
    /// This is a requested control, not a measure of reconstructed quality.
    fn quality_point(&self) -> Option<(&'static str, u16)> {
        None
    }
    fn bit_depth(&self) -> u8 {
        8
    }
    fn quality_intent(&self) -> Option<u8> {
        None
    }
    /// A verified single-slice VBR session with one frame of decode lead.
    /// Enforce the same picture-order contract on movie samples.
    fn b1_vbr(&self) -> bool {
        false
    }
    /// If present, every HEVC slice must carry this luma QP and the
    /// parameter sets must exclude local QP changes.
    fn fixed_luma_qp(&self) -> Option<u8> {
        None
    }
    /// An independently encoded trial IDR for fixed-QP, all-intra software.
    /// The default does not authorize any software quality request.
    fn intra_qp_probe(&self) -> Option<&[u8]> {
        None
    }
    /// Number of input pictures satisfied from an exact fixed-QP IDR
    /// repeat, excluding trial pictures. Report only after successful drain.
    fn reused_idrs(&self) -> Option<u32> {
        None
    }
    /// Complete groups replayed from the first closed group by an
    /// installed software recipe. Excludes the seed and any rebuilt tail.
    fn replayed_groups(&self) -> Option<u32> {
        None
    }
    /// An explicit low-delay software AV1 recipe can plan a shorter
    /// sync interval for a static card. The sample checker enforces it.
    fn av1_card_period(&self) -> Option<u32> {
        None
    }
    /// Tight NV12 or P010LE at the negotiated depth. A job accepting
    /// surfaces must continue to accept ordinary planar pictures.
    fn accepts_surface(&self) -> bool {
        false
    }
    /// The provider can skip sending identical input over the exchange.
    /// The encoder may still upload a full picture to its device.
    fn prefers_surface_reuse(&self) -> bool {
        false
    }
    /// Compare existing live surfaces without retaining an extra picture.
    fn prefers_borrowed_patches(&self) -> bool {
        false
    }
    /// The pipe writer can repeat the packed result of a planar upload.
    fn retains_last_planar(&self) -> bool {
        false
    }
    fn submit_surface(&mut self, _bytes: &[u8]) -> Result<()> {
        Err(ExportError::Unsupported("no semiplanar transport".into()))
    }
    /// Can the helper reconstruct changes against the previous surface?
    fn accepts_surface_changes(&self) -> bool {
        false
    }
    /// Some consumes one frame and reports the actual exchange payload.
    /// Zero means identical bytes. None asks for a normal full submission.
    fn submit_surface_changes(&mut self, _previous: u64, _prior: &[u8], _bytes: &[u8]) -> Result<Option<u64>> {
        Ok(None)
    }
    /// Submit the preceding immutable surface again at the next display
    /// index. False consumes nothing and requests a normal upload.
    fn repeat_surface(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// Some opts into retained input and counts how many of those repeat
    /// submissions were fulfilled without sending a picture to the encoder.
    fn replayed_surfaces(&self) -> Option<u64> {
        None
    }
    /// Accept an immutable owner in place of copying a packed picture.
    /// An accepting job explicitly declines optional search advice.
    fn accepts_shared_i420(&self) -> bool {
        false
    }
    fn submit_shared_i420(&mut self, _picture: SharedI420) -> Result<()> {
        Err(ExportError::Unsupported("no shared I420 transport".into()))
    }
    /// Whether this provider retains the two most recent planar inputs.
    fn retains_planar_pair(&self) -> bool {
        false
    }
    /// Submit the same input as display ordinal `source` at the next index.
    /// True consumes one new picture. False requires a normal submission.
    /// Retained bytes are input only, never permission to repeat a packet.
    fn repeat_planar(&mut self, _source: u64) -> Result<bool> {
        Ok(false)
    }
    /// Replace one contiguous byte span (possibly empty) in each of Y/U/V
    /// from the retained source generation, then submit one new picture.
    /// Offsets are plane-relative. False consumes nothing. Any error is terminal.
    fn patch_planar(&mut self, _source: u64, _changes: [(usize, &[u8]); 3]) -> Result<bool> {
        Ok(false)
    }
    /// Low-aligned planar 10-bit codes in the same order as submit.
    fn submit10(&mut self, _y: &[u16], _u: &[u16], _v: &[u16]) -> Result<()> {
        Err(ExportError::Unsupported("no hardware Main10 input".into()))
    }
    /// The `avcC`, `hvcC` or `av1C` record.
    fn codec_config(&self) -> &[u8];
    /// How many frames early every sample's `dts` is, so that reordered frames still have
    /// `pts >= dts` (0: decoded in presentation order).
    fn reorder(&self) -> u32;
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()>;
    /// Submit Y/U/V once with optional analytic advice for this display index.
    /// Both success values consume the frame. Return true only for actual use
    /// of advice. An error ends the job, even if input was already consumed.
    ///
    /// Region is half-open in the opened picture. Motion points to the preceding
    /// display sample in quarter pixels (right/down positive, `[0, 0]` for still).
    /// That sample may be absent from the reference list. Keep advice bound to
    /// the input through reorder. Never force a key, reference, QP or skip.
    /// Preserve ordinary decisions and decline unless the provider supports it.
    fn submit_with_priors(
        &mut self,
        [y, u, v]: [&[u8]; 3],
        _index: u64,
        _region: Option<PxRect>,
        _motion_qpel: Option<[i16; 2]>,
        _possible_cut: bool,
        _qp_delta: Option<i8>,
    ) -> Result<bool> {
        self.submit(y, u, v)?;
        Ok(false)
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>>;
    /// End the stream and return the rest of it.
    fn finish(&mut self) -> Result<Vec<HardwarePacket>>;
    /// What came back is not usable: end the job, and remember that this encoder is broken.
    fn reject(&mut self, why: &str);
}

fn other_format(format: OutputFormat) -> String {
    format!("external encoding is for H.264, HEVC and AV1 movies, not {}", format.label())
}

/// Formats with their own writer never reach the provider's open check.
pub(crate) fn check_format(cx: &Cx) -> Result<()> {
    let format = cx.output.format;
    if let Some(hook) = cx.job.options.hardware
        && !takes(format)
    {
        let why = other_format(format);
        if hook.requires_hardware_api() {
            return Err(ExportError::Encode(format!("hardware encoding required: {why}")));
        }
        cx.note_hardware(Err(why));
    }
    Ok(())
}

/// What the export needs that a hardware request cannot say, or the request.
fn request(cx: &Cx, w: u32, h: u32, rate: FrameRate, codes: Codes) -> std::result::Result<HardwareRequest, String> {
    let om = cx.output;
    let codec = match om.format {
        OutputFormat::H264 => HardwareCodec::H264,
        OutputFormat::Hevc => HardwareCodec::Hevc,
        OutputFormat::Av1 => HardwareCodec::Av1,
        other => return Err(other_format(other)),
    };
    if cx.options.staged_timeline {
        return Err("private timeline renders use the built-in encoder".into());
    }
    if om.channels != Channels::Rgb {
        return Err("the video helper requires RGB output".into());
    }
    if codec == HardwareCodec::H264 && !matches!(om.h264_preset, H264Preset::Balanced | H264Preset::Auto) {
        return Err("the video helper cannot set the requested H.264 preset".into());
    }
    // Only the bounded, strict AVC comparison owns its sink through commit.
    // Ordinary callbacks and cut intermediates remain file-only for helpers.
    #[cfg(feature = "sealed-track")]
    let private_capture = cx.sealing_avc;
    #[cfg(not(feature = "sealed-track"))]
    let private_capture = false;
    if cx.sink.is_some() && !private_capture {
        return Err("hardware encoding writes to files only".into());
    }
    if cx.settings.field_render != FieldRender::Off {
        return Err("hardware encoding is for progressive frames only".into());
    }
    if codec != HardwareCodec::H264 {
        let o = &om.codec;
        if o.level.is_some() {
            return Err(format!("hardware encoding cannot promise level {}", o.level_label()));
        }
    }
    if codes != (Codes { primaries: 1, transfer: 1, matrix: 1 }) {
        return Err("hardware encoding is for Rec. 709 colour only".into());
    }
    let odd = !w.is_multiple_of(2) || !h.is_multiple_of(2);
    let supported = codec == HardwareCodec::Av1 && cx.job.options.hardware.is_some_and(|hook| hook.accepts_odd_av1());
    if w == 0 || h == 0 || (odd && !supported) || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return Err(format!("hardware encoding cannot take a {w}×{h} picture"));
    }
    let (Ok(num), Ok(den)) = (u32::try_from(rate.num), u32::try_from(rate.den)) else {
        return Err("the frame rate is too large for hardware encoding".into());
    };
    if num == 0 || den == 0 || om.bitrate_kbps == 0 {
        return Err("the video helper needs a positive frame rate and bitrate".into());
    }
    let bit_depth = if codec != HardwareCodec::H264 { om.codec.profile.bit_depth() } else { 8 };
    let quality = (codec != HardwareCodec::H264 && om.codec.rate_control == RateControlMode::Quality).then(|| om.codec.quality.clamp(1, 100));
    let frames = cx.settings.frame_count(cx.comp().ok_or("missing hardware export composition")?);
    let bitrate_kbps = om.bitrate_kbps;
    let keyint = om.keyint(rate.as_f64());
    let Codes { primaries, transfer, matrix } = codes;
    Ok(HardwareRequest { codec, bit_depth, quality, frames, width: w, height: h, rate: [num, den], bitrate_kbps, keyint, primaries, transfer, matrix })
}

/// Count successful submissions and attach separate output totals only
/// after a validated drain. Neither measures copies or driver bandwidth.
#[derive(Default)]
pub(crate) struct InputTraffic {
    pub(crate) probe: Option<crate::render_queue::EncoderProbe>,
    pub(crate) pending: AtomicU64,
    planar: AtomicU64,
    shared_i420: AtomicU64,
    surface: AtomicU64,
    mapped: AtomicU64,
    repeated: AtomicU64,
    planar_repeats: AtomicU64,
    patch_saved: AtomicU64,
    equal_surfaces: AtomicU64,
    patches: AtomicU64,
    patch_packed: AtomicU64,
    patch_copied: AtomicU64,
    patch_declined: AtomicU64,
    patch_unavailable: bool,
    surface_saved: AtomicU64,
    expected: u64,
    pixels: u64,
    samples: u64,
    depth: u8,
    direct: bool,
    output: OnceLock<String>,
    backpressure: OnceLock<String>,
    render: BitDepth,
}

impl InputTraffic {
    fn new(r: &HardwareRequest, direct: bool, render: BitDepth) -> Self {
        let pixels = u64::from(r.width) * u64::from(r.height);
        let samples = pixels + 2 * u64::from(r.width.div_ceil(2)) * u64::from(r.height.div_ceil(2));
        Self { expected: r.frames, pixels, samples, depth: r.bit_depth, direct, render, ..Self::default() }
    }

    fn summary(&self) -> String {
        let planar = self.planar.load(Ordering::Relaxed);
        let surface = self.surface.load(Ordering::Relaxed);
        let mapped = self.mapped.load(Ordering::Relaxed);
        let repeated = self.repeated.load(Ordering::Relaxed);
        let planar_saved = self.patch_saved.load(Ordering::Relaxed);
        let surface_saved = self.surface_saved.load(Ordering::Relaxed);
        let saved = planar_saved.saturating_add(surface_saved);
        let accepted = u128::from(planar) + u128::from(surface);
        let (layout, bpp, bytes) = if self.depth == 10 { ("P010LE", "3", u128::from(self.samples) * 2) } else { ("NV12", "1.5", u128::from(self.samples)) };
        let density = if self.samples * 2 == self.pixels * 3 { format!("{bpp} B/px") } else { "ceil-sized chroma".into() };
        let offered = if self.direct { "planar or semiplanar" } else { "planar" };
        let source = if self.depth == 10 && self.render == BitDepth::Bpc8 { "8 bpc render, byte-derived 10-bit codes" } else { self.render.label() };
        let transferred = (accepted * bytes).saturating_sub(u128::from(saved));
        let density = if saved == 0 { density } else { format!("{:.3} B/px", transferred as f64 / (accepted * u128::from(self.pixels)) as f64) };
        let mut summary = format!(
            "planned {} frames at {} bits ({offered}, source {source}), submitted {planar} planar and {surface} {layout}, {transferred} input bytes ({density})",
            self.expected, self.depth
        );
        if planar_saved != 0 {
            summary.push_str(&format!(", {planar_saved} input bytes avoided by planar patches"));
        }
        if surface_saved != 0 {
            let count = self.patches.load(Ordering::Relaxed);
            summary.push_str(&format!(", {count} partial surface uploads ({surface_saved} exchange bytes avoided)"));
        }
        let packed = self.patch_packed.load(Ordering::Relaxed);
        let copied = self.patch_copied.load(Ordering::Relaxed);
        let declined = self.patch_declined.load(Ordering::Relaxed);
        if self.patch_unavailable {
            summary.push_str(", surface comparison unavailable for job length, geometry or memory budget");
        } else if packed != 0 || copied != 0 || declined != 0 {
            summary.push_str(&format!(", surface comparison packed {packed} planar, copied {copied} baselines, declined {declined} pictures"));
        }
        if repeated != 0 {
            let all = accepted + u128::from(repeated);
            let avg = transferred as f64 / (all * u128::from(self.pixels)) as f64;
            summary.push_str(&format!(
                ", {repeated} additional retained submissions ({} input bytes avoided, {avg:.3} B/px across all submissions)",
                u128::from(repeated) * bytes
            ));
            let equal = self.equal_surfaces.load(Ordering::Relaxed);
            if equal != 0 {
                summary.push_str(&format!(", {equal} retained by full surface comparison"));
            }
            let planar = self.planar_repeats.load(Ordering::Relaxed);
            if planar != 0 {
                summary.push_str(&format!(", {planar} repeated from planar input"));
            }
        }
        let shared = self.shared_i420.load(Ordering::Relaxed);
        if shared != 0 {
            summary.push_str(&format!(", {shared} shared I420 inputs ({} shared bytes, pipe traffic depends on replay)", u128::from(shared) * bytes));
        }
        if mapped != 0 {
            summary.push_str(&format!(", {mapped} from GPU mappings ({} bytes borrowed, helper transfer remains)", u128::from(mapped) * bytes));
        }
        summary
    }
}

pub(crate) struct Receipt {
    pub traffic: Arc<InputTraffic>,
    pub description: String,
    pub quality_point: Option<(&'static str, u16)>,
}

impl Receipt {
    pub fn summary(&self) -> String {
        let mut text = format!("{}, {}", self.description, self.traffic.summary());
        for observed in [self.traffic.output.get(), self.traffic.backpressure.get()].into_iter().flatten() {
            text.push_str(", ");
            text.push_str(observed);
        }
        text
    }
}

/// The hardware encoder of this movie, or `None`: the built-in one runs, and the log says why.
pub(crate) fn open<'a>(cx: &Cx<'a>, w: u32, h: u32, rate: FrameRate, codes: Codes) -> Result<Option<Hardware<'a>>> {
    let Some(hook) = cx.job.options.hardware.filter(|_| takes(cx.output.format)) else { return Ok(None) };
    let opened = request(cx, w, h, rate, codes).map_err(HardwareRefusal::Declined).and_then(|request| {
        // Reserve the submission worker, the two planar exchange slots
        // and one session as a unit before opening a provider. The helper
        // separately bounds packet and drain space. Driver memory is external.
        #[cfg(not(target_arch = "wasm32"))]
        let grant = if crate::resources::enabled() {
            let samples = u64::from(w) * u64::from(h) + 2 * u64::from(w.div_ceil(2)) * u64::from(h.div_ceil(2));
            let bytes = usize::try_from(samples * if request.bit_depth == 10 { 4 } else { 2 }).ok();
            let reserved = bytes.and_then(|n| crate::resources::try_acquire(1, n, 1));
            Some(reserved.ok_or_else(|| HardwareRefusal::Declined("hardware session or exchange budget unavailable".into()))?)
        } else {
            None
        };
        let hint = std::cell::OnceCell::new();
        let one_picture = |budget| {
            *hint.get_or_init(|| match request.codec {
                HardwareCodec::Av1 => cx.one_av1_picture(request.frames, budget),
                _ => cx.one_movie_picture(request.frames, budget),
            })
        };
        let screen_graphics = std::cell::LazyCell::new(|| {
            cx.comp().is_some_and(|comp| {
                let first = cx.settings.frame_time(comp, 0);
                let last = cx.settings.frame_time(comp, request.frames.saturating_sub(1));
                screen::graphics(comp, first, last)
            })
        });
        let suffix = std::cell::OnceCell::new();
        let tail = |budget| *suffix.get_or_init(|| cx.movie_tail(request.frames, budget));
        let job = hook.open_with_scene_hints(&request, cx.job.options.stop, &one_picture, &tail, &|| *screen_graphics)?;
        if hook.requires_hardware_api() && !job.uses_hardware_api() {
            return Err(HardwareRefusal::Declined("provider did not confirm a hardware API".into()));
        }
        let mut hardware = Hardware::new(job, &request, codes, cx.project.settings.bit_depth).map_err(HardwareRefusal::Declined)?;
        hardware.lease_surface = hardware.job.accepts_surface()
            && hardware.job.uses_hardware_api()
            && cx.surface_lease((request.width, request.height), request.bit_depth, std::env::var_os("EFFECTCRAFT_GPU_SURFACE_LEASE").as_deref());
        #[cfg(not(target_arch = "wasm32"))]
        let hardware = Hardware { _grant: grant, ..hardware };
        Ok(hardware)
    });
    if cx.job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
        return Err(ExportError::Cancelled);
    }
    match opened {
        Ok(hardware) => Ok(Some(hardware)),
        Err(HardwareRefusal::Declined(why)) if hook.requires_hardware_api() => Err(ExportError::Encode(format!("hardware encoding required: {why}"))),
        Err(HardwareRefusal::Declined(why)) => {
            // No provider survived open and no source was drawn. Never arm
            // this on a later submit failure, even before its first send.
            let reuse = hook.fallback_history() && crate::kept::enable_fallback_history(cx);
            let _ = cx.hardware_open_refused.set(reuse);
            cx.note_hardware(Err(why));
            Ok(None)
        }
        Err(HardwareRefusal::Stopped) => Err(ExportError::Cancelled),
    }
}

pub(crate) struct Hardware<'a> {
    lease_surface: bool,
    job: Box<dyn HardwareJob + 'a>,
    // Weak identity prevents address reuse without pinning the GPU slot.
    previous: Option<Weak<Pixels>>,
    compare: Option<PackedComparison>,
    borrowed_patches: bool,
    live_planes: Option<planar::Live>,
    planar: Option<planar::Pair>,
    baseline: Option<patch::Baseline>,
    traffic: Arc<InputTraffic>,
    bit_depth: u8,
    width: u32,
    height: u32,
    entry: SampleEntry,
    headers: Headers,
    readback: Readback,
    cqp: Option<u8>,
    rate: [u32; 2],
    samples: Samples,
    // Fields drop in order. Close the provider before returning its credits.
    #[cfg(not(target_arch = "wasm32"))]
    _grant: Option<crate::resources::Grant>,
}

impl<'a> Hardware<'a> {
    fn new(mut job: Box<dyn HardwareJob + 'a>, r: &HardwareRequest, codes: Codes, render: BitDepth) -> std::result::Result<Hardware<'a>, String> {
        let cqp = job.fixed_luma_qp();
        let offline = if let Some((crf, mut trial)) = job.take_offline_av1_trial() {
            if job.uses_hardware_api()
                || job.accepts_surface()
                || job.reorder() != 0
                || cqp.is_some()
                || job.av1_film_grain()
                || job.av1_superres_denom().is_some()
                || job.av1_card_period().is_some()
            {
                job.reject("conflicting offline AV1 controls");
                return Err("conflicting offline AV1 controls".into());
            }
            if let Err(why) = trial.admit(r, crf, job.codec_config()) {
                job.reject(&why);
                return Err(why);
            }
            Some(trial)
        } else {
            None
        };
        if r.quality.is_some() && !job.uses_hardware_api() && offline.is_none() {
            let proof = job.intra_qp_probe().filter(|_| cqp.is_some()).ok_or_else(|| "missing fixed-QP software trial".to_string());
            if let Err(why) = proof.and_then(|idr| r.validate_intra_qp(job.codec_config(), idr)) {
                job.reject(&why);
                return Err(why);
            }
        }
        if job.bit_depth() != r.bit_depth || job.quality_intent() != r.quality {
            let why = "hardware did not confirm requested depth and quality intent";
            job.reject(why);
            return Err(why.into());
        }
        if let Some((scale, q)) = job.quality_point()
            && (!job.on_hardware() || scale.trim().is_empty() || !(1..=1000).contains(&q))
        {
            let why = "unconfirmed hardware quality point";
            job.reject(why);
            return Err(why.into());
        }
        if cqp.is_some() && (cqp != r.hevc_cqp() || job.reorder() != 0 || job.quality_point().is_some()) {
            let why = "conflicting fixed-QP hardware request";
            job.reject(why);
            return Err(why.into());
        }
        let reorder = job.reorder();
        let b1 = job.b1_vbr();
        if b1 && (reorder != 1 || r.quality.is_some() || r.codec == HardwareCodec::Av1 || r.keyint < 3) {
            return Err("conflicting B1 VBR request".into());
        }
        let grain = job.av1_film_grain();
        if grain && job.uses_hardware_api() {
            let why = "film grain requires an explicit software recipe";
            job.reject(why);
            return Err(why.into());
        }
        let config = match job.av1_superres_denom() {
            Some(d @ 9..=16) if !job.uses_hardware_api() && !job.accepts_surface() && r.codec == HardwareCodec::Av1 && reorder == 0 && !grain => {
                sample_entry(job.codec_config(), r, false, d)
            }
            Some(_) => Err("fixed AV1 super-resolution requires a low-delay planar software recipe".into()),
            None if !r.width.is_multiple_of(2) || !r.height.is_multiple_of(2) => Err("odd input requires the planar super-resolution recipe".into()),
            None => r.configuration(job.codec_config(), reorder, grain),
        };
        let (mut entry, headers) = match config {
            Ok(entry) => entry,
            Err(e) => {
                let why = format!("the hardware encoder's codec configuration is not usable: {e}");
                job.reject(&why);
                return Err(why);
            }
        };
        tag_nclx_limited(&mut entry, codes);
        let mut samples = Samples::new(r, reorder);
        samples.offline = offline;
        samples.b1 = b1.then(b1::Output::default);
        if let Some(period) = job.av1_card_period() {
            if r.codec != HardwareCodec::Av1
                || r.bit_depth != 8
                || job.uses_hardware_api()
                || job.accepts_surface()
                || reorder != 0
                || !(2..=r.keyint.min(300)).contains(&period)
                || r.frames / u64::from(period) < 2
            {
                let why = "invalid AV1 card sync interval";
                job.reject(why);
                return Err(why.into());
            }
            samples.card_period = Some(period);
        }
        let surfaces = job.accepts_surface() && job.uses_hardware_api();
        let policy = std::env::var_os("EFFECTCRAFT_RETAIN_SURFACE");
        let enabled = policy.as_deref().is_some_and(|v| v == "1");
        let compare = surfaces && (policy.is_none() || enabled) && job.prefers_surface_reuse();
        let changes = surfaces && job.accepts_surface_changes();
        let baseline = if changes { patch::Baseline::new(r) } else { None };
        let traffic = InputTraffic {
            probe: job.encoder_probe(),
            patch_unavailable: changes && baseline.is_none(),
            ..InputTraffic::new(r, job.accepts_surface(), render)
        };
        Ok(Hardware {
            lease_surface: false,
            previous: (surfaces && (compare || enabled || job.replayed_surfaces().is_some())).then(Weak::new),
            compare: compare.then(PackedComparison::default),
            borrowed_patches: compare && !changes && job.prefers_borrowed_patches(),
            live_planes: (compare && baseline.is_none() && job.retains_last_planar()).then(planar::Live::default),
            baseline,
            planar: (r.bit_depth == 8 && !job.accepts_surface() && job.retains_planar_pair()).then(planar::Pair::default),
            traffic: Arc::new(traffic),
            job,
            bit_depth: r.bit_depth,
            width: r.width,
            height: r.height,
            entry,
            headers,
            readback: Readback::default(),
            cqp,
            rate: r.rate,
            samples,
            #[cfg(not(target_arch = "wasm32"))]
            _grant: None,
        })
    }
}

impl Hardware<'_> {
    pub(crate) fn prefers_early_submit(&self) -> bool {
        self.job.prefers_early_submit()
    }

    pub(crate) fn evidence(&self) -> crate::render_queue::EncoderEvidence {
        use crate::render_queue::EncoderEvidence;
        if self.job.on_hardware() {
            EncoderEvidence::HardwareSessionReported
        } else if self.job.uses_hardware_api() {
            EncoderEvidence::HardwareApiOnly
        } else {
            EncoderEvidence::External
        }
    }

    pub(crate) fn receipt(&self) -> Receipt {
        let what = if self.job.on_hardware() {
            "hardware encoder"
        } else if self.job.uses_hardware_api() {
            "external encoder (hardware execution unverified)"
        } else {
            "external encoder (it does not say that it is hardware)"
        };
        let mut description = format!("{what}: {}", self.job.description());
        if self.baseline.is_some() {
            description.push_str(", exact surface patch comparison enabled");
        } else if self.borrowed_patches {
            description.push_str(", live surface patch comparison enabled");
        }
        if self.live_planes.is_some() {
            description.push_str(", planar repeats enabled");
        }
        Receipt { description, traffic: self.traffic.clone(), quality_point: self.job.quality_point() }
    }

    fn retained(&mut self) -> Result<Vec<Packet>> {
        self.traffic.repeated.fetch_add(1, Ordering::Relaxed);
        self.samples.submitted += 1;
        let packets = self.job.take_packets()?;
        self.checked(packets, false)
    }

    fn changed_surface(&mut self, written: u64, compared: bool) -> Result<Vec<Packet>> {
        if written == 0 {
            if compared {
                self.traffic.equal_surfaces.fetch_add(1, Ordering::Relaxed);
            }
            return self.retained();
        }
        let bytes = self.traffic.pixels * 3 / if self.bit_depth == 10 { 1 } else { 2 };
        let saved = bytes.checked_sub(written).ok_or_else(|| ExportError::Encode("invalid surface patch byte count".into()))?;
        self.traffic.surface.fetch_add(1, Ordering::Relaxed);
        self.traffic.patches.fetch_add(1, Ordering::Relaxed);
        self.traffic.surface_saved.fetch_add(saved, Ordering::Relaxed);
        self.samples.submitted += 1;
        let packets = self.job.take_packets()?;
        self.checked(packets, false)
    }

    fn checked(&mut self, packets: Vec<HardwarePacket>, last: bool) -> Result<Vec<Packet>> {
        let first = self.samples.taken == 0;
        let checked = self.samples.check(packets).and_then(|packets| {
            for (i, packet) in packets.iter().enumerate() {
                if self.samples.offline.is_some() {
                    // Samples::one already verified every coded reference,
                    // repeat slot and sequence against the trial.
                    self.readback.charge(packet.data.len())?;
                    continue;
                }
                let keep_prior = self.samples.reorder > 0 && (!first || i != 0);
                let slices = self
                    .headers
                    .parse_slices(&packet.data, &mut self.readback, self.cqp, keep_prior)
                    .map_err(|why| format!("invalid video slice header: {why}"))?;
                if let Some(b1) = &mut self.samples.b1 {
                    b1.movie(packet, &self.headers, &slices, self.rate)?;
                } else if self.job.uses_hardware_api() {
                    self.readback.delivery(packet.data.len(), packet.cto, self.samples.reorder, self.rate);
                }
            }
            if self.traffic.probe.is_some() {
                self.traffic.pending.store(self.samples.submitted.saturating_sub(self.samples.taken as u64), Ordering::Relaxed);
            }
            if last {
                self.samples.complete()?;
                if let Some(waits) = self.job.backpressure() {
                    let _ = self.traffic.backpressure.set(waits.to_owned());
                }
                if let Some(mut observed) = self.readback.summary(self.samples.submitted, self.rate) {
                    if let Some(b1) = &self.samples.b1 {
                        b1.append(&mut observed);
                    }
                    if let Some(count) = self.job.replayed_surfaces() {
                        observed.push_str(&format!(", {count} retained frames replayed without encoder submission"));
                    }
                    if let Some(reused) = self.job.reused_idrs() {
                        if self.cqp.is_none() || self.samples.keyint != 1 || u64::from(reused) >= self.samples.submitted {
                            return Err("invalid fixed-QP IDR reuse count".into());
                        }
                        observed.push_str(&format!(", helper reported {reused} repeated IDRs served without encoding"));
                    }
                    if self.job.av1_film_grain()
                        && let Some(level) = self.job.av1_scene_grain_level()
                    {
                        observed.push_str(&format!(", first-picture estimate requested film grain denoise level {level}"));
                    }
                    let groups = self.job.replayed_groups();
                    if let Some(period) = self.samples.card_period {
                        let period = u64::from(period);
                        let complete = self.samples.submitted / period;
                        if complete < 2 || groups.map(u64::from) != Some(complete - 1) {
                            return Err("missing or incorrect static AV1 group count".into());
                        }
                        let tail = self.samples.submitted % period;
                        observed.push_str(&format!(", static AV1 period {period}, {tail} additional prefix frames"));
                    }
                    if let Some(groups) = groups {
                        let period = self.samples.card_period.map_or(self.samples.keyint as u64, u64::from);
                        if self.job.uses_hardware_api()
                            || self.samples.reorder != 0
                            || !(2..=300).contains(&period)
                            || self.samples.submitted / period < 2
                            || u64::from(groups) >= self.samples.submitted / period
                        {
                            return Err("invalid software group replay count".into());
                        }
                        let frames = u64::from(groups) * period;
                        observed.push_str(&format!(", helper reported {groups} replayed groups ({frames} frames)"));
                    }
                    let _ = self.traffic.output.set(observed);
                }
            }
            Ok(packets)
        });
        checked.map_err(|why| {
            self.job.reject(&why);
            ExportError::Encode(why)
        })
    }
}

/// Only the analytic model describes prepared planes. A sampled RGBA
/// prefix is never evidence about a hardware reference or its chroma.
fn analytic_prior(hints: &Priors, index: u64, size: (u32, u32)) -> Option<SolidPrior> {
    let source = hints.source?;
    if hints.index != index || hints.size != size || !matches!(source.confidence, Confidence::Analytic) || (index == 0 && source.transition.is_some()) {
        return None;
    }
    if let Some(r) = source.region {
        if r.x0 >= r.x1 || r.y0 >= r.y1 || r.x1 > size.0 || r.y1 > size.1 || source.qp_delta.is_some_and(|q| q != -1) {
            return None;
        }
    } else if source.qp_delta.is_some() || source.transition != Some(Transition::PossibleCut) {
        return None;
    }
    if let Some(Transition::Motion { dx, dy }) = source.transition
        && ((dx, dy) == (0, 0) || dx.unsigned_abs() > 256 || dy.unsigned_abs() > 256)
    {
        return None;
    }
    Some(source)
}

impl VideoEncoder for Hardware<'_> {
    fn no_input_dispatched(&self) -> bool {
        self.samples.submitted == 0 && self.job.no_input_dispatched()
    }

    fn sample_entry(&self) -> SampleEntry {
        self.entry.clone()
    }
    fn input(&self, depth: BitDepth) -> Input {
        if self.job.accepts_surface() {
            let lease = self.lease_surface;
            match (self.bit_depth, depth) {
                (8, BitDepth::Bpc8) if !lease => return Input::ByteSurface(ByteSurface::Nv12),
                (10, BitDepth::Bpc8) => return Input::ByteSurface(ByteSurface::P010Le),
                (8, _) => return Input::Surface { format: SurfaceFormat::Nv12 { dither: depth != BitDepth::Bpc8 }, lease },
                (10, BitDepth::Bpc16 | BitDepth::Bpc32) => return Input::Surface { format: SurfaceFormat::P010Le, lease },
                _ => {}
            }
        }
        match (self.bit_depth, depth) {
            (10, BitDepth::Bpc8) => Input::Yuv420(Codes420::Ten.into()),
            (10, _) => Input::Main10 { share_with_gop: false },
            _ => Input::Yuv420(Yuv420::default()),
        }
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        self.encode_with_priors(pixels, index, None)
    }
    fn encode_shared(&mut self, pixels: &Arc<Pixels>, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        if self.bit_depth == 8
            && index == self.samples.submitted
            && self.previous.is_none()
            && self.planar.is_none()
            && self.job.accepts_shared_i420()
            && let Some(input) = SharedI420::new(pixels, self.width, self.height)
        {
            if hints.is_some() {
                log::debug!(target: "effectcraft_export", "hardware prior index={index} declined=shared-software-input");
            }
            self.job.submit_shared_i420(input)?;
            self.traffic.planar.fetch_add(1, Ordering::Relaxed);
            self.traffic.shared_i420.fetch_add(1, Ordering::Relaxed);
            self.samples.submitted += 1;
            let packets = self.job.take_packets()?;
            return self.checked(packets, false);
        }
        if let Some(baseline) = &self.baseline
            && index == self.samples.submitted
        {
            let Some(current) = baseline.prepare(pixels, self.bit_depth, self.traffic.render) else {
                self.traffic.patch_declined.fetch_add(1, Ordering::Relaxed);
                return self.encode_with_priors(pixels, index, hints);
            };
            if current.packing == patch::Packing::Packed {
                self.traffic.patch_packed.fetch_add(1, Ordering::Relaxed);
            }
            let written = if let Some((source, prior, bytes)) = baseline.pair(&current.picture, index) {
                self.job.submit_surface_changes(source, prior, bytes)?
            } else {
                None
            };
            let packets = match written {
                None => self.encode_with_priors(&current.picture, index, hints)?,
                Some(n) => self.changed_surface(n, current.packing == patch::Packing::EqualCodes)?,
            };
            if let Some(state) = &mut self.baseline {
                match state.record(current, index, written == Some(0)) {
                    Some(false) => {}
                    Some(true) => {
                        self.traffic.patch_copied.fetch_add(1, Ordering::Relaxed);
                    }
                    None => {
                        self.traffic.patch_declined.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            return Ok(packets);
        }
        if let Some(live) = &mut self.live_planes
            && index == self.samples.submitted
            && let Some(input) = planar::Identity::any_depth(pixels)
        {
            let packets = if let Some(source) = live.source(&input, pixels, index)
                && self.job.repeat_planar(source)?
            {
                self.traffic.planar_repeats.fetch_add(1, Ordering::Relaxed);
                self.retained()?
            } else {
                self.encode_with_priors(pixels, index, hints)?
            };
            if let Some(live) = &mut self.live_planes {
                live.last = Some((index, input));
            }
            return Ok(packets);
        }
        if let Some(pair) = &self.planar
            && index == self.samples.submitted
            && let Some(input) = planar::Identity::new(pixels)
        {
            let packets = if let Some(source) = pair.source(&input, index) {
                if self.job.repeat_planar(source)? { self.retained()? } else { self.encode_with_priors(pixels, index, hints)? }
            } else if let Some(patch) = pair.patch(pixels, index, self.width, self.height)
                && self.job.patch_planar(patch.source, patch.planes)?
            {
                self.traffic.planar.fetch_add(1, Ordering::Relaxed);
                self.traffic.patch_saved.fetch_add(patch.saved, Ordering::Relaxed);
                self.samples.submitted += 1;
                let packets = self.job.take_packets()?;
                self.checked(packets, false)?
            } else {
                self.encode_with_priors(pixels, index, hints)?
            };
            if let Some(pair) = &mut self.planar {
                pair.record(input, index);
            }
            return Ok(packets);
        }
        if let Some(previous) = &self.previous
            && matches!(&**pixels, Pixels::ByteSurface(..) | Pixels::Surface(..) | Pixels::Mapped(_))
        {
            let current = Arc::downgrade(pixels);
            if index == self.samples.submitted {
                let same = previous.ptr_eq(&current);
                let mut equal = false;
                if !same
                    && let Some(compare) = &mut self.compare
                    && let Some(old) = previous.upgrade()
                {
                    if self.borrowed_patches {
                        if let Some(source) = index.checked_sub(1)
                            && let Some((prior, bytes)) = compare.surface_candidate(&old, pixels)
                        {
                            if let Some(n) = self.job.submit_surface_changes(source, prior, bytes)? {
                                self.previous = Some(current);
                                return self.changed_surface(n, true);
                            }
                            compare.decline_dense();
                        }
                    } else {
                        equal = compare.equal_surface(&old, pixels);
                    }
                }
                if (same || equal) && self.job.repeat_surface()? {
                    // A freshly rendered equal frame may outlive the old
                    // allocation. Track the last accepted display tick.
                    self.previous = Some(current);
                    if equal {
                        self.traffic.equal_surfaces.fetch_add(1, Ordering::Relaxed);
                    }
                    return self.retained();
                }
            }
            let packets = self.encode_with_priors(pixels, index, hints)?;
            self.previous = Some(current);
            return Ok(packets);
        }
        self.encode_with_priors(pixels, index, hints)
    }
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, hints: Option<&Priors>) -> Result<Vec<Packet>> {
        // Only an accepted shared submission can publish a new reference.
        if let Some(live) = &mut self.live_planes {
            live.last = None;
        }
        if let Some(state) = &mut self.baseline {
            state.clear();
        }
        if let Some(previous) = &mut self.previous {
            *previous = Weak::new();
        }
        if index != self.samples.submitted {
            return Err(ExportError::Encode("hardware stream skipped or repeated a frame index".into()));
        }
        let surface = match pixels {
            Pixels::ByteSurface(layout, bytes) => Some((*layout == ByteSurface::P010Le, true, bytes.as_slice(), false)),
            Pixels::Surface(layout, bytes) => {
                Some((*layout == SurfaceFormat::P010Le, *layout == SurfaceFormat::Nv12 { dither: false }, bytes.as_slice(), false))
            }
            Pixels::Mapped(lease) if lease.size == (self.width, self.height) => {
                let byte_source = lease.format == SurfaceFormat::Nv12 { dither: false };
                Some((lease.format == SurfaceFormat::P010Le, byte_source, lease.bytes(), true))
            }
            Pixels::Mapped(_) => return Err(planes_mismatch()),
            Pixels::Rgba(_) if self.bit_depth == 10 => return Err(planes_mismatch()),
            _ => None,
        };
        if let Some((ten, byte_source, bytes, mapped)) = surface {
            if !self.job.accepts_surface() || ten != (self.bit_depth == 10) || byte_source != (self.traffic.render == BitDepth::Bpc8) {
                return Err(planes_mismatch());
            }
            // The provider must finish reading this borrow synchronously.
            // Delayed packets own their exchange slot independently.
            self.job.submit_surface(bytes)?;
            if mapped {
                self.traffic.mapped.fetch_add(1, Ordering::Relaxed);
            }
            self.traffic.surface.fetch_add(1, Ordering::Relaxed);
            self.samples.submitted += 1;
            let packets = self.job.take_packets()?;
            return self.checked(packets, false);
        }
        let frame = pixels.planes(self.bit_depth, self.width, self.height)?;
        if let Frame420::Bits10(p) = &*frame {
            self.job.submit10(&p.y, &p.u, &p.v)?;
            self.traffic.planar.fetch_add(1, Ordering::Relaxed);
            self.samples.submitted += 1;
            let packets = self.job.take_packets()?;
            return self.checked(packets, false);
        }
        let Frame420::Bits8(p) = &*frame else { return Err(planes_mismatch()) };
        if let Some(source) = hints.and_then(|h| analytic_prior(h, index, (self.width, self.height))) {
            let motion = match source.transition {
                Some(Transition::Motion { dx, dy }) => Some([dx, dy]),
                Some(Transition::Still) => Some([0, 0]),
                _ => None,
            };
            let cut = source.transition == Some(Transition::PossibleCut);
            let used = self.job.submit_with_priors([&p.y, &p.u, &p.v], index, source.region, motion, cut, source.qp_delta)?;
            let outcome = if used { "provider-reported use" } else { "declined by provider" };
            log::debug!(target: "effectcraft_export", "hardware prior index={index} {outcome}");
        } else {
            if hints.is_some() {
                log::debug!(target: "effectcraft_export", "hardware prior index={index} declined=invalid-or-unsupported");
            }
            self.job.submit(&p.y, &p.u, &p.v)?;
        }
        self.samples.submitted += 1;
        self.traffic.planar.fetch_add(1, Ordering::Relaxed);
        let packets = self.job.take_packets()?;
        self.checked(packets, false)
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        // A helper could return one valid sample per input for a truncated
        // render. Catch that upstream error before drain, without blaming
        // the device or accepting the prefix as the requested movie.
        let (submitted, expected) = (self.samples.submitted, self.traffic.expected);
        if submitted != expected {
            return Err(ExportError::Encode(format!("submitted {submitted} frames for a hardware stream of {expected} frames")));
        }
        let rest = self.job.finish()?;
        self.checked(rest, true)
    }
    fn media_start(&self) -> Option<i64> {
        (self.samples.reorder > 0).then(|| self.samples.reorder * self.samples.den)
    }
}

/// The sample entry of a configuration that shows the picture asked for.
fn sample_entry(config: &[u8], r: &HardwareRequest, grain: bool, denom: u8) -> std::result::Result<(SampleEntry, Headers), String> {
    if !matches!((r.codec, r.bit_depth), (_, 8) | (HardwareCodec::Hevc | HardwareCodec::Av1, 10)) {
        return Err("unsupported hardware profile depth".into());
    }
    if r.codec == HardwareCodec::Av1 {
        let c = Av1Config::parse(config).map_err(|e| e.to_string())?;
        let own = obu::configured(&c.config_obus, r, grain, denom)?;
        if c != own {
            return Err("av1C and its sequence header disagree".into());
        }
        let sequence = c.config_obus.clone();
        let geometry = obu::geometry::Geometry::new(&sequence, (r.width, r.height), denom)?;
        let entry = SampleEntry::video(FourCc(*b"av01"), CodecConfig::Av1(c), r.width as u16, r.height as u16);
        return Ok((entry, Headers::Av1 { sequence, geometry }));
    }
    if config.first() != Some(&1) {
        return Err("unknown codec configuration version".into());
    }
    let (w, h) = (r.width as u16, r.height as u16);
    let same = |what: &str, got: (u32, u32), depth: (u32, u32), chroma: u32| {
        if got == (r.width, r.height) && depth == (r.bit_depth.into(), r.bit_depth.into()) && chroma == 1 {
            Ok(())
        } else {
            Err(format!(
                "{what} {}×{}, {}-bit, chroma format {chroma}, where {}-bit 4:2:0 {}×{} was asked for",
                got.0, got.1, depth.0, r.bit_depth, r.width, r.height
            ))
        }
    };
    match r.codec {
        HardwareCodec::H264 => {
            let c = AvcConfig::parse(config).map_err(|e| e.to_string())?;
            let sps = headers::avc_sps(&c)?;
            if sps.profile_idc != 100 || !sps.frame_mbs_only {
                return Err(format!("profile {} where progressive High (100) was asked for", sps.profile_idc));
            }
            let (_, _, cw, ch) = sps.crop_rect();
            same("H.264", (cw, ch), (sps.bit_depth_luma, sps.bit_depth_chroma), sps.chroma_format_idc)?;
            let headers = Headers::avc(&c, sps, r)?;
            Ok((SampleEntry::avc(c, w, h), headers))
        }
        HardwareCodec::Hevc => {
            let c = HevcConfig::parse(config).map_err(|e| e.to_string())?;
            let (vps, sps, pps) = (c.vps(), c.sps(), c.pps());
            let ([_, ..], [sps], [_, ..], 4) = (&vps[..], &sps[..], &pps[..], c.length_size) else {
                return Err("it needs a VPS, one SPS, a PPS and 4-byte NAL lengths".into());
            };
            if vps.iter().any(|n| n.len() < 3 || n[0] >> 1 != 32) || pps.iter().any(|n| n.len() < 3 || n[0] >> 1 != 34) {
                return Err("its VPS or PPS is not one".into());
            }
            let headers = Headers::hevc(&c, sps, r)?;
            let sps = HevcSps::parse(sps).map_err(|e| e.to_string())?;
            let profile = if r.bit_depth == 10 { 2 } else { 1 };
            if sps.profile_idc != profile || sps.tier {
                return Err(format!("profile {} where HEVC profile {profile}, Main tier was asked for", sps.profile_idc));
            }
            same("HEVC", sps.picture_size, (sps.bit_depth_luma, sps.bit_depth_chroma), sps.chroma_format_idc)?;
            Ok((SampleEntry::hevc(c, w, h), headers))
        }
        HardwareCodec::Av1 => Err("unexpected AV1 configuration".into()),
    }
}

/// Whether an AV1 sample, which must be one whole shown picture, is a clean start for decoding.
pub fn av1_sample_is_key(sample: &[u8]) -> std::result::Result<bool, String> {
    obu::picture(sample)
}

/// Checks a hardware encoder's samples as far as their structure shows it (only a decoder can tell
/// whether the picture is right): each is one picture of whole NAL units, they are in decoding order a
/// frame apart, and every submitted frame comes back exactly once.
struct Samples {
    offline: Option<Box<ReorderedAv1>>,
    b1: Option<b1::Output>,
    codec: HardwareCodec,
    den: i64,
    reorder: i64,
    keyint: i64,
    card_period: Option<u32>,
    last_key: i64,
    submitted: u64,
    taken: i64,
    /// Every frame before this one came back.
    whole_to: i64,
    /// Generic reorder window. B1 infers its sole pending anchor from `whole_to`.
    ahead: BTreeSet<i64>,
}

impl Samples {
    fn new(r: &HardwareRequest, reorder: u32) -> Samples {
        let (den, keyint) = (i64::from(r.rate[1]), i64::from(r.keyint));
        Samples {
            offline: None,
            b1: None,
            codec: r.codec,
            den,
            reorder: i64::from(reorder),
            keyint,
            card_period: None,
            last_key: 0,
            submitted: 0,
            taken: 0,
            whole_to: 0,
            ahead: BTreeSet::new(),
        }
    }

    fn check(&mut self, packets: Vec<HardwarePacket>) -> std::result::Result<Vec<Packet>, String> {
        packets.into_iter().map(|p| self.one(p)).collect()
    }

    fn one(&mut self, p: HardwarePacket) -> std::result::Result<Packet, String> {
        let n = self.taken;
        let wrong = |why: String| format!("the hardware encoder's sample {n} is not usable: {why}");
        let key = match &mut self.offline {
            Some(state) => state.push(&p.data),
            None => picture(self.codec, &p.data),
        }
        .map_err(wrong)?;
        if key != p.key {
            return Err(wrong("it is marked as a key frame and holds none, or the other way round".into()));
        }
        if let Some(period) = self.card_period
            && key != (n % i64::from(period) == 0)
        {
            return Err(wrong("the static AV1 sync cadence changed".into()));
        }
        if key {
            self.last_key = n;
        } else if n - self.last_key >= self.keyint {
            return Err(wrong(format!("a key frame is due every {} frames", self.keyint)));
        }
        let dts = (n - self.reorder).checked_mul(self.den);
        if dts != Some(p.dts) {
            return Err(wrong(format!("its decoding time is {}, not {} ({} frames early)", p.dts, dts.unwrap_or_default(), self.reorder)));
        }
        if self.b1.is_some() {
            return self.one_b1(p).map_err(wrong);
        }
        let frame = p.pts.div_euclid(self.den);
        let new = p.pts.rem_euclid(self.den) == 0 && frame >= self.whole_to && frame < self.submitted as i64 && self.ahead.insert(frame);
        if !new {
            return Err(wrong(format!("no frame is due at its time {}", p.pts)));
        }
        if n == 0 && !(key && frame == 0) {
            return Err(wrong("the movie must start with frame 0 as a key frame".into()));
        }
        // A complete permutation at drain can still straddle a sync sample.
        // Starting there would lose a picture or show one from the old group.
        if key && (frame != n || self.whole_to != n) {
            return Err(wrong("presentation order crosses a key frame".into()));
        }
        while self.ahead.remove(&self.whole_to) {
            self.whole_to += 1;
        }
        if self.ahead.len() as i64 > self.reorder {
            return Err(wrong(format!("frame {} is missing", self.whole_to)));
        }
        let cto = p.pts.checked_sub(p.dts).filter(|d| *d >= 0).and_then(|d| i32::try_from(d).ok());
        let cto = cto.ok_or_else(|| wrong(format!("it is decoded at {} and shown at {}", p.dts, p.pts)))?;
        self.taken += 1;
        Ok(Packet { data: p.data, key, cto })
    }

    fn complete(&self) -> std::result::Result<(), String> {
        if let Some(b1) = &self.b1 {
            b1.drained()?;
            if self.whole_to != self.taken {
                return Err("unfilled B1 presentation time at drain".into());
            }
        }
        if self.offline.as_ref().is_some_and(|state| !state.complete()) {
            return Err("incomplete offline AV1 movie".into());
        }
        if self.taken as u64 == self.submitted {
            return Ok(());
        }
        Err(format!("the hardware encoder took {} frames but gave back {} samples", self.submitted, self.taken))
    }
}

/// The next NAL unit of `rest`: never more than one at a time, as nothing here is trusted.
fn next_nal<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, tail) = rest.split_first_chunk::<4>()?;
    let (nal, tail) = tail.split_at_checked(u32::from_be_bytes(*len) as usize)?;
    *rest = tail;
    Some(nal)
}

/// Whether `sample`, which must be one picture of whole NAL units, is a clean start for decoding.
pub(crate) fn picture(codec: HardwareCodec, sample: &[u8]) -> std::result::Result<bool, String> {
    if codec == HardwareCodec::Av1 {
        return obu::picture(sample);
    }
    let mut rest = sample;
    let (mut starts, mut key, mut other) = (0, false, false);
    while !rest.is_empty() {
        let nal = next_nal(&mut rest).ok_or("its NAL units are broken")?;
        let header = if codec == HardwareCodec::H264 { 1 } else { 2 };
        let (Some(&first), Some(&slice)) = (nal.first(), nal.get(header)) else { return Err("it has an empty NAL unit".into()) };
        if first & 0x80 != 0 {
            return Err("it has a broken NAL unit".into());
        }
        // (HEVC: the one layer, and a temporal id that may exist)
        if codec == HardwareCodec::Hevc && (first & 1 != 0 || nal[1] >> 3 != 0 || nal[1] & 7 == 0) {
            return Err("it has a NAL unit of another layer".into());
        }
        let kind = if codec == HardwareCodec::H264 { first & 0x1f } else { first >> 1 & 0x3f };
        let vcl = match (codec, kind) {
            (HardwareCodec::H264, 5) | (HardwareCodec::Hevc, 19 | 20) => Some(true),
            (HardwareCodec::H264, 1) | (HardwareCodec::Hevc, 0..=5) => Some(false),
            // (delimiters, filler and supplemental information)
            (HardwareCodec::H264, 6 | 9 | 12) | (HardwareCodec::Hevc, 35 | 38..=40) => None,
            // (the end of a sequence, after its last picture)
            (HardwareCodec::H264, 10 | 11) | (HardwareCodec::Hevc, 36 | 37) if starts > 0 => None,
            (HardwareCodec::H264, 7 | 8) | (HardwareCodec::Hevc, 32..=34) => return Err("it repeats parameter sets".into()),
            _ => return Err(format!("it has a NAL unit of type {kind}")),
        };
        let Some(idr) = vcl else { continue };
        // (the first slice of a picture starts at block 0: a one bit)
        starts += u32::from(slice & 0x80 != 0);
        *(if idr { &mut key } else { &mut other }) = true;
    }
    match (starts, key && other) {
        (1, false) => Ok(key),
        _ => Err(format!("it holds {starts} pictures, not one")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delayed_surface_job(frames: u64, accept_repeat: bool) -> (Hardware<'static>, HardwareRequest) {
        delayed_input_job(frames, accept_repeat, false)
    }

    fn delayed_input_job(frames: u64, accept_repeat: bool, planes: bool) -> (Hardware<'static>, HardwareRequest) {
        use craft_video::hevc::{Encoder, EncoderConfig, Profile};

        // A delayed provider. Observe uploads separately from display ticks.
        struct Keeper {
            config: Vec<u8>,
            accept_repeat: bool,
            planes: bool,
        }

        impl HardwareJob for Keeper {
            fn description(&self) -> String {
                "test".into()
            }
            fn on_hardware(&self) -> bool {
                true
            }
            fn codec_config(&self) -> &[u8] {
                &self.config
            }
            fn reorder(&self) -> u32 {
                0
            }
            fn accepts_surface(&self) -> bool {
                true
            }
            fn submit_surface(&mut self, bytes: &[u8]) -> Result<()> {
                assert!(!bytes.is_empty());
                Ok(())
            }
            fn repeat_surface(&mut self) -> Result<bool> {
                Ok(self.accept_repeat)
            }
            fn prefers_surface_reuse(&self) -> bool {
                self.planes
            }
            fn retains_last_planar(&self) -> bool {
                self.planes
            }
            fn repeat_planar(&mut self, _: u64) -> Result<bool> {
                assert!(self.planes);
                Ok(self.accept_repeat)
            }
            fn submit_surface_changes(&mut self, _: u64, prior: &[u8], bytes: &[u8]) -> Result<Option<u64>> {
                assert_eq!(prior.len(), bytes.len());
                let changed = prior.iter().zip(bytes).filter(|(a, b)| a != b).count();
                Ok((self.accept_repeat && changed <= bytes.len() / 4).then_some(changed as u64))
            }
            fn submit(&mut self, _: &[u8], _: &[u8], _: &[u8]) -> Result<()> {
                assert!(self.planes, "unexpected planar upload");
                Ok(())
            }
            fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
                Ok(Vec::new())
            }
            fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
                panic!("only testing input")
            }
            fn reject(&mut self, why: &str) {
                panic!("{why}")
            }
        }

        let mut cfg = EncoderConfig::new(64, 64, 30, 1);
        cfg.profile = Profile::Main;
        cfg.keyint = 2;
        (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (1, 1, 1);
        let config = Encoder::new(cfg).unwrap().hvcc();
        let r = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: None,
            frames,
            width: 64,
            height: 64,
            rate: [30, 1],
            bitrate_kbps: 1000,
            keyint: 2,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let job = Keeper { config, accept_repeat, planes };
        let mut hw = Hardware::new(Box::new(job), &r, Codes { primaries: 1, transfer: 1, matrix: 1 }, BitDepth::Bpc8).unwrap();
        if !planes {
            hw.previous = Some(Weak::new());
            hw.compare = Some(PackedComparison::default());
        }
        (hw, r)
    }

    #[test]
    fn live_planar_submissions_restart_after_unshared_input_and_handle_refusal_once() {
        use effectcraft_raster::yuv::Planes;

        let make = || {
            let frame = Frame420::Bits8(Planes { y: vec![16; 4096], u: vec![91; 1024], v: vec![161; 1024] });
            Arc::new(Pixels::Yuv420(Yuv420::default(), frame))
        };
        let a = make();
        let b = make();
        for accept in [true, false] {
            let (mut hw, request) = delayed_input_job(5, accept, true);
            hw.encode_shared(&a, 0, None).unwrap();
            hw.encode_shared(&b, 1, None).unwrap();
            hw.encode(&a, 2).unwrap();
            hw.encode_shared(&b, 3, None).unwrap();
            hw.encode_shared(&b, 4, None).unwrap();
            assert_eq!(hw.samples.submitted, request.frames);
            assert_eq!(hw.traffic.planar.load(Ordering::Relaxed), if accept { 3 } else { 5 });
            assert_eq!(hw.traffic.planar_repeats.load(Ordering::Relaxed), if accept { 2 } else { 0 });
            assert_eq!(hw.traffic.patch_packed.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn short_movie_compares_gpu_planes_leases_and_cpu_retries_without_pinning_them() {
        use effectcraft_raster::yuv::Planes;

        let (mut hw, r) = delayed_surface_job(8, true);
        hw.baseline = Some(patch::Baseline::new(&r).unwrap());
        let frame = Arc::new(Frame420::Bits8(Planes { y: vec![16; 4096], u: vec![91; 1024], v: vec![161; 1024] }));
        let native = Arc::new(Pixels::Yuv420(Yuv420::default(), frame.as_ref().clone()));
        let mut bytes = vec![16; 4096];
        bytes.extend([91, 161].repeat(1024));
        let mapped = |data: Vec<u8>| {
            Arc::new(Pixels::Mapped(effectcraft_render::SurfaceLease {
                format: SurfaceFormat::Nv12 { dither: false },
                size: (64, 64),
                storage: Box::new(data),
            }))
        };
        hw.encode_shared(&native, 0, None).unwrap();
        hw.encode_shared(&native, 1, None).unwrap();
        for index in 2..4 {
            hw.encode_shared(&Arc::new(Pixels::Held420(Arc::clone(&frame))), index, None).unwrap();
        }
        hw.encode_shared(&mapped(bytes.clone()), 4, None).unwrap();
        let mut pulse = bytes.clone();
        pulse[6143] ^= 1;
        let lease = mapped(pulse);
        let weak = Arc::downgrade(&lease);
        hw.encode_shared(&lease, 5, None).unwrap();
        drop(lease);
        assert!(weak.upgrade().is_none());
        bytes.reserve(6144);
        let retry = Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, bytes));
        let weak = Arc::downgrade(&retry);
        hw.encode_shared(&retry, 6, None).unwrap();
        drop(retry);
        assert!(weak.upgrade().is_none());
        hw.encode_shared(&native, 7, None).unwrap();
        assert_eq!(hw.samples.submitted, r.frames);
        assert_eq!(hw.traffic.patch_packed.load(Ordering::Relaxed), 1);
        assert_eq!(hw.traffic.equal_surfaces.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.patch_copied.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 5);
        assert_eq!(hw.traffic.patches.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.surface_saved.load(Ordering::Relaxed), 2 * 6143);
    }

    #[test]
    fn patch_decline_resubmits_once_and_equal_bytes_cannot_bypass_geometry_or_source_depth() {
        use effectcraft_raster::yuv::Planes;

        let (mut hw, mut request) = delayed_surface_job(2, false);
        hw.baseline = Some(patch::Baseline::new(&request).unwrap());
        let frame = Frame420::Bits8(Planes { y: vec![16; 4096], u: vec![16; 1024], v: vec![16; 1024] });
        let native = Arc::new(Pixels::Yuv420(Yuv420::default(), frame));
        hw.encode_shared(&native, 0, None).unwrap();
        let wrong_size = Arc::new(Pixels::Mapped(effectcraft_render::SurfaceLease {
            format: SurfaceFormat::Nv12 { dither: false },
            size: (32, 128),
            storage: Box::new(vec![16_u8; 6144]),
        }));
        let wrong_depth = Arc::new(Pixels::Surface(SurfaceFormat::Nv12 { dither: true }, vec![16; 6144]));
        let baseline = hw.baseline.as_ref().unwrap();
        assert!(baseline.pair(&wrong_size, 1).is_none());
        assert!(baseline.pair(&wrong_depth, 1).is_none());
        hw.encode_shared(&native, 1, None).unwrap();
        assert_eq!(hw.samples.submitted, request.frames);
        assert_eq!(hw.traffic.surface.load(Ordering::Relaxed), request.frames);
        assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 0);
        request.width -= 1;
        assert!(patch::Baseline::new(&request).is_none());
    }

    #[test]
    fn retained_input_tracks_allocation_identity_without_pinning_the_mapping() {
        let (mut hw, r) = delayed_surface_job(5, true);
        let mapped = |byte: u8| {
            Arc::new(Pixels::Mapped(effectcraft_render::SurfaceLease {
                format: SurfaceFormat::Nv12 { dither: false },
                size: (64, 64),
                storage: Box::new(vec![byte; 6144]),
            }))
        };
        let a = mapped(16);
        let b = mapped(17);
        // Draining a prefix must fail locally, even for a delayed provider
        // that has issued no packets. Keeper panics on finish or rejection.
        let (mut short, _) = delayed_surface_job(r.frames, true);
        short.encode_shared(&a, 0, None).unwrap();
        assert!(matches!(short.flush(), Err(ExportError::Encode(_))));
        drop(short);
        for (k, picture) in [&a, &a, &b, &a, &a].into_iter().enumerate() {
            hw.encode_shared(picture, k as u64, None).unwrap();
        }
        assert_eq!(hw.traffic.mapped.load(Ordering::Relaxed), 3);
        assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 2);
        assert_eq!(hw.samples.submitted, r.frames);
        let weak = Arc::downgrade(&a);
        drop(a);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn borrowed_patches_follow_live_inputs_and_do_not_keep_a_window_alive() {
        let (mut hw, request) = delayed_surface_job(6, true);
        hw.borrowed_patches = true;
        let fresh = |value| {
            let mut bytes = vec![16; 6144];
            bytes[5001] = value; // Between the five cheap rejection samples.
            Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, bytes))
        };
        let base = fresh(128);
        let pulse = fresh(129);
        let restored = fresh(128);
        let next = fresh(128);
        for (k, picture) in [&base, &pulse, &restored, &next, &next].into_iter().enumerate() {
            hw.encode_shared(picture, k as u64, None).unwrap();
        }
        let weak = Arc::downgrade(&next);
        drop(next);
        assert!(weak.upgrade().is_none());
        hw.encode_shared(&base, 5, None).unwrap();
        assert_eq!(hw.samples.submitted, request.frames);
        assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.patches.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.surface.load(Ordering::Relaxed), 4);
        assert_eq!(hw.traffic.patch_copied.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn held_surfaces_require_a_live_equal_picture_and_an_enabled_comparison() {
        let owned = |last| {
            let mut bytes = vec![16; 6144];
            bytes[6143] = last;
            Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, bytes))
        };
        let (mut held, r) = delayed_surface_job(5, true);
        let first = owned(128);
        let next = owned(128);
        held.encode_shared(&first, 0, None).unwrap();
        held.encode_shared(&next, 1, None).unwrap();
        drop(first);
        held.encode_shared(&next, 2, None).unwrap();
        // A changed final chroma byte and then an expired reference both
        // require fresh uploads, even though the latter has equal bytes.
        held.encode_shared(&owned(129), 3, None).unwrap();
        held.encode_shared(&owned(129), 4, None).unwrap();
        assert_eq!(held.traffic.surface.load(Ordering::Relaxed), 3);
        assert_eq!(held.traffic.repeated.load(Ordering::Relaxed), 2);
        assert_eq!(held.samples.submitted, r.frames);
        let (mut ordinary, _) = delayed_surface_job(2, true);
        ordinary.compare = None;
        ordinary.encode_shared(&next, 0, None).unwrap();
        ordinary.encode_shared(&owned(128), 1, None).unwrap();
        assert_eq!(ordinary.traffic.repeated.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn equal_owned_surfaces_follow_the_last_live_picture_and_still_submit_each_tick() {
        let (mut hw, r) = delayed_surface_job(12, true);
        let fresh = || Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, vec![16; 6144]));
        let mut picture = fresh();
        hw.encode_shared(&picture, 0, None).unwrap();
        for k in 1..10 {
            let next = fresh();
            hw.encode_shared(&next, k, None).unwrap();
            picture = next;
        }
        assert_eq!(hw.traffic.surface.load(Ordering::Relaxed), 1);
        assert_eq!(hw.traffic.equal_surfaces.load(Ordering::Relaxed), 9);
        let mut changed = vec![16; 6144];
        changed[5001] = 17; // One chroma byte between the rejection probes.
        let changed = Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, changed));
        hw.encode_shared(&changed, 10, None).unwrap();
        drop(picture);
        hw.encode_shared(&changed, 11, None).unwrap();
        assert_eq!(hw.traffic.surface.load(Ordering::Relaxed), 2);
        assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 10);
        assert_eq!(hw.samples.submitted, r.frames);
    }

    #[test]
    fn expired_or_declined_surface_is_uploaded_and_packing_must_match() {
        let fresh = || Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, vec![16; 6144]));
        for accept in [true, false] {
            let (mut hw, _) = delayed_surface_job(2, accept);
            let first = fresh();
            hw.encode_shared(&first, 0, None).unwrap();
            if accept {
                drop(first);
            }
            hw.encode_shared(&fresh(), 1, None).unwrap();
            assert_eq!(hw.traffic.surface.load(Ordering::Relaxed), 2);
            assert_eq!(hw.traffic.repeated.load(Ordering::Relaxed), 0);
        }
        let mut compare = PackedComparison::default();
        let deep = || Pixels::Surface(SurfaceFormat::P010Le, vec![0; 12288]);
        assert!(compare.equal_surface(&deep(), &deep()));
        assert!(!compare.equal_surface(&deep(), &Pixels::ByteSurface(ByteSurface::P010Le, vec![0; 12288])));
        assert!(!compare.equal_surface(&deep(), &Pixels::Surface(SurfaceFormat::Nv12 { dither: true }, vec![0; 12288])));
        let mut changed = vec![0; 12288];
        changed[10_202] = 64;
        assert!(!compare.equal_surface(&deep(), &Pixels::Surface(SurfaceFormat::P010Le, changed)));
    }

    #[test]
    fn hardware_advice_is_bound_to_the_input_and_a_representable_transition() {
        let size = (64, 48);
        let region = PxRect { x0: 1, y0: 2, x1: 64, y1: 48 };
        let solid = SolidPrior {
            layer: effectcraft_project::LayerId(1),
            region: Some(region),
            transition: Some(Transition::Motion { dx: -4, dy: 0 }),
            qp_delta: Some(-1),
            confidence: Confidence::Analytic,
        };
        let prior = |source, index| Priors { index, size, source: Some(source), repeated_rows: None, still_input: false, search: Vec::new() };
        let hints = prior(solid, 8);
        assert_eq!(analytic_prior(&hints, 8, size).and_then(|s| s.transition), solid.transition);
        assert!(analytic_prior(&hints, 9, size).is_none());
        assert!(analytic_prior(&hints, 8, (128, 48)).is_none());
        assert!(analytic_prior(&prior(solid, 0), 0, size).is_none());
        for invalid in [
            SolidPrior { region: Some(PxRect { x1: 65, ..region }), ..solid },
            SolidPrior { transition: Some(Transition::Motion { dx: i16::MIN, dy: 0 }), ..solid },
            SolidPrior { region: None, ..solid },
            SolidPrior { confidence: Confidence::Sampled, ..solid },
        ] {
            assert!(analytic_prior(&prior(invalid, 8), 8, size).is_none());
        }
    }

    #[test]
    fn fixed_qp_reads_the_predicted_slice_even_when_both_idrs_match() {
        use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile, RateControl};

        for (bit_depth, profile) in [(8, Profile::Main), (10, Profile::Main10)] {
            let request = HardwareRequest {
                codec: HardwareCodec::Hevc,
                bit_depth,
                quality: Some(70),
                frames: 3,
                width: 64,
                height: 64,
                rate: [30, 1],
                bitrate_kbps: 1000,
                keyint: 2,
                primaries: 1,
                transfer: 1,
                matrix: 1,
            };
            let encode = |qp| {
                let mut cfg = EncoderConfig::new(64, 64, 30, 1);
                cfg.profile = profile;
                cfg.keyint = 2;
                cfg.rate = RateControl::ConstantQp(qp);
                (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (1, 1, 1);
                let mut enc = Encoder::new(cfg).unwrap();
                let frame = Frame { y: &[64; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
                (enc.hvcc(), std::array::from_fn::<_, 3, _>(|_| enc.encode(&frame).unwrap().data))
            };
            let qp = request.hevc_cqp().unwrap();
            let (config, mut probe) = encode(qp);
            request.validate_cqp_probe(&config, &probe).unwrap();
            let intra = HardwareRequest { keyint: 1, ..request };
            assert_eq!(intra.validate_intra_qp(&config, &probe[0]).is_ok(), bit_depth == 8);
            assert!(intra.validate_intra_qp(&config, &probe[1]).is_err());
            assert!(request.validate_intra_qp(&config, &probe[0]).is_err());
            let wrong_quality = HardwareRequest { quality: Some(30), ..intra };
            assert!(wrong_quality.validate_intra_qp(&config, &probe[0]).is_err());
            let (_, [_, wrong, _]) = encode(qp + 1);
            probe[1] = wrong;
            assert!(request.validate_cqp_probe(&config, &probe).unwrap_err().contains("slice luma QP"));
            let (_, mut headers) = request.configuration(&config, 0, false).unwrap();
            let mut observed = Readback::default();
            for packet in &probe {
                headers.validate(packet, &mut observed, None).unwrap();
            }
            let summary = observed.summary(3, request.rate).unwrap();
            assert!(summary.contains(&format!("{qp}..{}", qp + 1)));
            let bytes: usize = probe.iter().map(Vec::len).sum();
            assert!(summary.contains(&format!("{} bit/s", bytes * 8 * 10)));

            // Even an exact slice match is insufficient when the active
            // PPS permits localized changes below the slice header.
            let Headers::Hevc { sets, .. } = &mut headers else { panic!("expected HEVC") };
            let pps = Arc::get_mut(sets.values_mut().next().unwrap()).unwrap();
            pps.cu_qp_delta_enabled = true;
            assert!(headers.validate(&probe[0], &mut Readback::default(), Some(qp)).is_err());
        }
    }

    fn sample(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| (n.len() as u32).to_be_bytes().into_iter().chain(n.iter().copied())).collect()
    }

    /// H.264 samples `(pts, dts)` in frames, the first a key frame.
    fn check(reorder: u32, submitted: u64, times: &[(i64, i64)]) -> std::result::Result<Vec<i32>, String> {
        check_keys(reorder, submitted, times, &[0])
    }

    fn avc_samples(reorder: u32, submitted: u64) -> Samples {
        let codec = HardwareCodec::H264;
        let r = HardwareRequest {
            codec,
            bit_depth: 8,
            quality: None,
            frames: submitted,
            width: 64,
            height: 48,
            rate: [30_000, 1001],
            bitrate_kbps: 1000,
            keyint: 4,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let mut s = Samples::new(&r, reorder);
        s.submitted = submitted;
        s
    }

    fn avc_packet(pts: i64, dts: i64, key: bool) -> HardwarePacket {
        let nal = if key { 0x65 } else { 0x41 };
        HardwarePacket { data: sample(&[&[nal, 0x80, 1]]), pts: pts * 1001, dts: dts * 1001, key }
    }

    fn check_keys(reorder: u32, submitted: u64, times: &[(i64, i64)], keys: &[usize]) -> std::result::Result<Vec<i32>, String> {
        let mut s = avc_samples(reorder, submitted);
        let packets = times.iter().enumerate().map(|(i, &(pts, dts))| avc_packet(pts, dts, keys.contains(&i)));
        let out = s.check(packets.collect())?;
        s.complete()?;
        Ok(out.iter().map(|p| p.cto).collect())
    }

    #[test]
    fn early_idr_cannot_move_a_b1_cut_or_lend_its_picture_to_the_previous_group() {
        let early = || {
            let mut s = avc_samples(1, 5);
            s.b1 = Some(b1::Output::default());
            s.check(vec![avc_packet(0, -1, true), avc_packet(1, 0, false), avc_packet(2, 1, true)]).unwrap();
            s
        };
        assert!(early().one(avc_packet(4, 2, false)).is_err());
        assert!(early().check(vec![avc_packet(3, 2, false), avc_packet(4, 3, false)]).is_err());
        let mut closed = early();
        closed.check(vec![avc_packet(3, 2, false), avc_packet(4, 3, true)]).unwrap();
        closed.complete().unwrap();

        let mut split = avc_samples(1, 5);
        split.b1 = Some(b1::Output::default());
        split.check(vec![avc_packet(0, -1, true), avc_packet(2, 0, false)]).unwrap();
        split.check(vec![avc_packet(1, 1, false), avc_packet(3, 2, false), avc_packet(4, 3, true)]).unwrap();
        split.complete().unwrap();
    }

    #[test]
    fn a_complete_permutation_cannot_cross_an_idr_even_when_the_idr_itself_is_on_time() {
        let valid = [(0, -2), (2, -1), (1, 0), (3, 1), (4, 2)];
        assert!(check_keys(2, 5, &valid, &[0, 3]).is_ok());
        for pts in [[0, 1, 2, 4, 3], [0, 1, 4, 3, 2]] {
            let times = std::array::from_fn::<_, 5, _>(|i| (pts[i], valid[i].1));
            assert!(check_keys(2, 5, &times, &[0, 3]).unwrap_err().contains("crosses a key frame"));
        }
    }

    #[test]
    fn only_a_whole_movie_in_decoding_order_passes() {
        // A single delayed picture still needs its composition offset to survive the edit.
        assert_eq!(check(1, 1, &[(0, -1)]).unwrap(), [1001]);
        assert_eq!(check(0, 3, &[(0, 0), (1, 1), (2, 2)]).unwrap(), [0, 0, 0]);
        assert_eq!(check(1, 4, &[(0, -1), (2, 0), (1, 1), (3, 2)]).unwrap(), [1001, 2002, 0, 1001]);
        let wrong: [(u32, u64, &[(i64, i64)], &str); 9] = [
            (0, 5, &[(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)], "a key frame is due"),
            (0, 3, &[(0, 0), (1, 1)], "gave back 2 samples"),
            (0, 2, &[(0, 0), (0, 1)], "no frame is due"),
            (0, 2, &[(0, 0), (2, 1)], "no frame is due"),
            (0, 3, &[(0, 0), (2, 1), (1, 2)], "missing"),
            (1, 2, &[(0, 0), (1, 1)], "decoding time"),
            (0, 3, &[(0, 0), (1, 2), (2, 3)], "decoding time"),
            (1, 4, &[(0, -1), (2, 0), (3, 1), (1, 2)], "missing"),
            (0, 1, &[(1, 0)], "no frame is due"),
        ];
        for (reorder, submitted, times, why) in wrong {
            let e = check(reorder, submitted, times).unwrap_err();
            assert!(e.contains(why), "{times:?}: {e}");
        }
    }

    #[test]
    fn a_sample_is_one_picture_of_whole_units() {
        use HardwareCodec::{H264, Hevc};
        let ok: [(HardwareCodec, &[&[u8]], bool); 5] = [
            (H264, &[&[0x09, 0xf0], &[0x06, 5, 1], &[0x65, 0x80], &[0x65, 0x40]], true),
            (H264, &[&[0x41, 0x9a, 2]], false),
            (Hevc, &[&[0x4e, 1, 5], &[0x26, 1, 0x80], &[0x26, 1, 0x20]], true),
            (Hevc, &[&[0x02, 1, 0x80]], false),
            (Hevc, &[&[0x28, 1, 0x80]], true),
        ];
        for (codec, nals, key) in ok {
            assert_eq!(picture(codec, &sample(nals)), Ok(key), "{nals:x?}");
        }
        let bad: [(HardwareCodec, &[&[u8]]); 11] = [
            (Hevc, &[&[0x26, 0, 0x80]]),
            (Hevc, &[&[0x26, 9, 0x80]]),
            (H264, &[]),
            (H264, &[&[0x06, 5, 1]]),
            (H264, &[&[0x65, 0x80], &[0x41, 0x80]]),
            (H264, &[&[0x65, 0x80], &[0x41, 0x40]]),
            (H264, &[&[0x67, 100, 0], &[0x65, 0x80]]),
            (H264, &[&[0x65]]),
            // CRA with a picture that leads it: an open group of pictures.
            (Hevc, &[&[0x2a, 1, 0x80]]),
            (Hevc, &[&[0x10, 1, 0x80]]),
            (Hevc, &[&[0x42, 1, 1], &[0x26, 1, 0x80]]),
        ];
        for (codec, nals) in bad {
            assert!(picture(codec, &sample(nals)).is_err(), "{nals:x?}");
        }
        let mut cut = sample(&[&[0x65, 0x80, 1, 2]]);
        cut.pop();
        assert!(picture(H264, &cut).is_err());
        assert!(picture(H264, &[0, 0, 0, 1, 0x65, 0x80]).is_err(), "start codes instead of lengths");
    }
}
