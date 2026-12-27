//! VideoToolbox sessions: the only module of this program with `unsafe` code.
//!
//! Taken from FilmCraft (<https://github.com/storytold/filmcraft>, commit ec4c71fc8c73,
//! `crates/platform/src/videotoolbox_encode.rs`, MIT OR Apache-2.0) and reduced to what the video
//! helper protocol asks for: planar or biplanar 4:2:0 in, H.264 High or HEVC Main/Main10 out, bitrate or opt-in quality.
//! Changed here: the helper bounds delayed pictures, only IDR
//! pictures count as key frames, and there is no RGB input or constant bitrate.
//!
//! A hardware encoder is *required*, so a machine without one is declined when the session opens.
//! Frame reordering is off: compressed frames come out in presentation order. VideoToolbox encodes
//! asynchronously; its output callback runs on its own thread, under `catch_unwind`.

use crate::picture::{Import, Input, Picture};
use crate::pressure::{Pressure, Wait};
use crate::queue::{Queue, acquire, ticks as frame_ticks, validate_batch};
use crate::rate::{MAX_SIDE, Target, VtCodec, VtConfig, confirmed};
use crate::settings::{OBSERVED, Settings, number};
use std::ffi::{c_int, c_void};
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type as _};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface, CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferPoolAllocationThresholdKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, kCVReturnWouldExceedAllocationThreshold,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AllowOpenGOP, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ColorPrimaries,
    kVTCompressionPropertyKey_DataRateLimits, kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, kVTCompressionPropertyKey_YCbCrMatrix, kVTProfileLevel_H264_High_AutoLevel,
    kVTProfileLevel_HEVC_Main_AutoLevel, kVTProfileLevel_HEVC_Main10_AutoLevel, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

/// Biplanar Y + interleaved CbCr, video range.
fn pixel_format(codec: VtCodec) -> u32 {
    match codec {
        VtCodec::H264 | VtCodec::Hevc => kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        VtCodec::HevcMain10 => kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    }
}

fn profile(codec: VtCodec) -> &'static CFString {
    // SAFETY: immutable framework constants with static lifetime.
    unsafe {
        match codec {
            VtCodec::H264 => kVTProfileLevel_H264_High_AutoLevel,
            VtCodec::Hevc => kVTProfileLevel_HEVC_Main_AutoLevel,
            VtCodec::HevcMain10 => kVTProfileLevel_HEVC_Main10_AutoLevel,
        }
    }
}

/// Largest compressed frame accepted from the callback (a sanity cap on a size we do not control).
const MAX_FRAME_BYTES: usize = 64 << 20;

// Use the CFString key through the existing safe property wrappers. A missing key,
// rejected setting or unavailable readback disqualifies the session.
fn quality_key() -> CFRetained<CFString> {
    CFString::from_str("Quality")
}

fn speed_key() -> CFRetained<CFString> {
    CFString::from_str("PrioritizeEncodingSpeedOverQuality")
}

fn maximum_qp_key() -> CFRetained<CFString> {
    CFString::from_str("MaxAllowedFrameQP")
}

// Establish the delay cap before requesting a lookahead window. These
// are property values only. The driver chooses the actual analysis.
fn analysis_properties(config: VtConfig) -> impl Iterator<Item = (&'static str, i32)> {
    let n = config.lookahead_frames.map(i32::from);
    let qp = config.spatial_qp.map(|allow| {
        if allow { objc2_video_toolbox::kVTQPModulationLevel_Default } else { objc2_video_toolbox::kVTQPModulationLevel_Disable }
    });
    [("MaxFrameDelayCount", n), ("SuggestedLookAheadFrameCount", n), ("SpatialAdaptiveQPLevel", qp)]
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
}

/// One property to set, and later to read back under the same key.
struct Request {
    name: &'static str,
    key: CFRetained<CFString>,
    value: CFRetained<CFType>,
}

impl Request {
    fn new(name: &'static str, key: &CFString, value: &CFType) -> Self {
        Self { name, key: key.retain(), value: value.retain() }
    }

    fn named(name: &'static str, value: &CFType) -> Self {
        Self::new(name, &CFString::from_str(name), value)
    }
}

/// Everything a session is asked for, in the order it is set.
fn requests(c: &VtConfig) -> Result<Vec<Request>, String> {
    let interval = i32::try_from(c.keyframe_interval).map_err(|_| "keyframe interval is too large")?;
    // SAFETY: reading immutable framework constants.
    let (profile_key, realtime, reorder, open_gop, keyint, fps, average, limits) = unsafe {
        (
            kVTCompressionPropertyKey_ProfileLevel,
            kVTCompressionPropertyKey_RealTime,
            kVTCompressionPropertyKey_AllowFrameReordering,
            kVTCompressionPropertyKey_AllowOpenGOP,
            kVTCompressionPropertyKey_MaxKeyFrameInterval,
            kVTCompressionPropertyKey_ExpectedFrameRate,
            kVTCompressionPropertyKey_AverageBitRate,
            kVTCompressionPropertyKey_DataRateLimits,
        )
    };
    let off = CFBoolean::new(false);
    let mut all = vec![Request::new("ProfileLevel", profile_key, profile(c.codec)), Request::new("RealTime", realtime, off)];
    if c.prefer_quality() {
        all.push(Request::new("PrioritizeEncodingSpeedOverQuality", &speed_key(), off));
    }
    // The host negotiated zero reorder lead-in. Do not change the timing contract
    // to seek better quality.
    all.push(Request::new("AllowFrameReordering", reorder, off));
    // closed GOPs: every keyframe is an IDR picture, so every MP4 sync sample is a clean seek point
    all.push(Request::new("AllowOpenGOP", open_gop, off));
    all.push(Request::new("MaxKeyFrameInterval", keyint, &CFNumber::new_i32(interval)));
    all.push(Request::new("ExpectedFrameRate", fps, &CFNumber::new_f64(c.fps())));
    all.push(match c.target {
        Target::QualityPermille(q) => Request::new("Quality", &quality_key(), &CFNumber::new_f64(f64::from(q) / 1000.0)),
        Target::AverageBps(bps) => Request::new("AverageBitRate", average, &CFNumber::new_i32(bps)),
    });
    if let Some(bytes) = c.max_bytes {
        all.push(Request::new("DataRateLimits", limits, &data_rate_limits(bytes)));
    }
    all.extend(analysis_properties(*c).map(|(name, value)| Request::named(name, &CFNumber::new_i32(value))));
    if let Some(qp) = c.max_frame_qp {
        all.push(Request::new("MaxAllowedFrameQP", &maximum_qp_key(), &CFNumber::new_i32(i32::from(qp))));
    }
    for ((key, value, _), name) in VtEncoder::colour_properties().into_iter().zip(["ColorPrimaries", "TransferFunction", "YCbCrMatrix"]) {
        all.push(Request::new(name, key, value));
    }
    Ok(all)
}

/// Null for anything but a flag, number or string.
fn plain(value: &CFType) -> serde_json::Value {
    if let Some(flag) = value.downcast_ref::<CFBoolean>() {
        return flag.as_bool().into();
    }
    if let Some(n) = value.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64) {
        return number(n);
    }
    value.downcast_ref::<CFString>().map(ToString::to_string).into()
}

fn data_rate_limits(bytes: i32) -> CFRetained<CFArray<CFType>> {
    CFArray::<CFType>::from_objects(&[CFNumber::new_i32(bytes).as_ref(), CFNumber::new_f64(1.0).as_ref()])
}

/// One compressed frame in decoding order, which is presentation order (times in the config's timescale).
#[derive(Clone, Debug)]
pub struct VtPacket {
    /// Length-prefixed NAL units (4-byte lengths, as in an `avcC` / `hvcC` MP4 sample).
    pub data: Vec<u8>,
    pub key: bool,
    pub pts: i64,
    pub dts: i64,
}

/// The parameter sets of the stream (NAL units without length prefix), for the `avcC` / `hvcC` box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSets {
    /// HEVC only.
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    /// HEVC only: the `hvcC` record (HEVCDecoderConfigurationRecord) VideoToolbox wrote for the stream.
    pub hvcc: Option<Vec<u8>>,
}

/// State shared with the output callback (its `outputCallbackRefCon`). Owned by the session and
/// kept alive until the session is invalidated.
struct Shared {
    codec: VtCodec,
    timescale: i64,
    out: Mutex<Vec<VtPacket>>,
    failure: OnceLock<String>,
    params: Mutex<Option<ParamSets>>,
}

impl Shared {
    fn new(codec: VtCodec, timescale: u32) -> Self {
        Self { codec, timescale: i64::from(timescale), out: Mutex::default(), failure: OnceLock::new(), params: Mutex::default() }
    }

    fn check(&self) -> Result<(), String> {
        self.failure.get().map_or(Ok(()), |why| Err(why.clone()))
    }

    fn push(&self, output: Result<VtPacket, String>) {
        match output {
            Ok(packet) => self.out.lock().unwrap_or_else(PoisonError::into_inner).push(packet),
            Err(why) => {
                let _ = self.failure.set(why);
            }
        }
    }

    fn take(&self) -> Result<Vec<VtPacket>, String> {
        let packets = std::mem::take(&mut *self.out.lock().unwrap_or_else(PoisonError::into_inner));
        self.check()?;
        Ok(packets)
    }
}

/// A compression session with its callback state. Dropping it completes the pending frames and
/// invalidates the session before the callback state is freed.
struct Session {
    session: CFRetained<VTCompressionSession>,
    /// Pointed to by the session's callback: must outlive `session`.
    shared: Arc<Shared>,
    drained: bool,
}

// SAFETY: a VTCompressionSession and the CoreMedia / CoreVideo objects it uses may be used from
// any thread (Apple: "thread safe"); the encoder owning a `Session` is used by one thread at a time
// (`&mut self`), and the callback state is behind `Mutex`es.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is valid until released. Completing the frames lets any callback in
        // flight finish; invalidating guarantees none runs afterwards, so `shared` can be freed
        // when this function returns.
        unsafe {
            if !self.drained {
                let _ = self.session.complete_frames(invalid_time());
            }
            self.session.invalidate();
        }
    }
}

/// `kCMTimeInvalid`: "all pending frames" for `complete_frames`.
fn invalid_time() -> CMTime {
    CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 }
}

fn cm_time(value: i64, timescale: u32) -> CMTime {
    CMTime { value, timescale: timescale.min(i32::MAX as u32) as i32, flags: CMTimeFlags::Valid, epoch: 0 }
}

/// `t` in units of `1 / timescale` s, rounded to nearest; None for an invalid or non-numeric time.
fn ticks(t: CMTime, timescale: i64) -> Option<i64> {
    let (value, scale, flags) = (t.value, t.timescale, t.flags);
    if !flags.contains(CMTimeFlags::Valid) || flags.contains(CMTimeFlags::PositiveInfinity) || flags.contains(CMTimeFlags::NegativeInfinity) || scale <= 0 {
        return None;
    }
    let (num, den) = (i128::from(value) * i128::from(timescale), i128::from(scale));
    i64::try_from((2 * num + den).div_euclid(2 * den)).ok()
}

/// Whether length-prefixed NAL units hold an IDR slice: type 5 in H.264, 19 or 20 in
/// HEVC.
fn is_sync(data: &[u8], codec: VtCodec) -> Result<bool, String> {
    let mut pos = 0usize;
    let mut key = false;
    while pos < data.len() {
        let len_bytes = data.get(pos..pos + 4).ok_or("truncated NAL length")?;
        let len = u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        pos += 4;
        let end = pos.checked_add(len).filter(|e| *e <= data.len()).ok_or("NAL unit longer than the frame")?;
        let header = *data.get(pos).ok_or("empty NAL unit")?;
        key |= match codec {
            VtCodec::H264 => header & 0x1f == 5,
            VtCodec::Hevc | VtCodec::HevcMain10 => matches!((header >> 1) & 0x3f, 19 | 20),
        };
        pos = end;
    }
    Ok(key)
}

/// The `hvcC` record VideoToolbox wrote among the sample description extension atoms of an HEVC
/// format description (the container's own codec configuration, exactly as QuickTime writes it).
fn hvcc_record(format: &CMFormatDescription) -> Option<Vec<u8>> {
    // SAFETY: `format` is valid; the key is an immutable framework constant; the result is a
    // retained property list (or none).
    let atoms = unsafe { format.extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms) }?;
    let atoms = atoms.downcast::<CFDictionary>().ok()?;
    // SAFETY: CoreMedia documents this extension as a dictionary from four-character-code strings
    // to property lists; every CoreFoundation object is a `CFType`.
    let atoms: &CFDictionary<CFString, CFType> = unsafe { atoms.cast_unchecked() };
    let data = atoms.get(&CFString::from_str("hvcC"))?.downcast::<CFData>().ok()?;
    let bytes = data.to_vec();
    (!bytes.is_empty() && bytes.len() <= 65_535).then_some(bytes)
}

/// The parameter sets of the first compressed frame's format description: SPS / PPS for H.264,
/// VPS / SPS / PPS and the `hvcC` record for HEVC.
fn read_param_sets(sample: &CMSampleBuffer, codec: VtCodec) -> Result<ParamSets, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let format = unsafe { sample.format_description() }.ok_or("compressed frame without a format description")?;
    let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
    let (mut index, mut count) = (0usize, 1usize);
    while index < count && index < 16 {
        let (mut ptr, mut size, mut total, mut nal_len): (*const u8, usize, usize, c_int) = (std::ptr::null(), 0, 0, 0);
        // SAFETY: the out-pointers are valid for the call; the returned pointer is only read
        // while `format` (retained above) is alive.
        let status = unsafe {
            match codec {
                VtCodec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len),
                VtCodec::Hevc | VtCodec::HevcMain10 => {
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len)
                }
            }
        };
        if status != 0 {
            return Err(format!("cannot read the {codec:?} parameter sets ({status})"));
        }
        if nal_len != 4 {
            return Err(format!("unexpected NAL length size {nal_len}"));
        }
        count = total;
        if ptr.is_null() || size == 0 || size > 65_535 {
            return Err("empty or oversized parameter set".into());
        }
        // SAFETY: VideoToolbox returned `size` readable bytes at `ptr`, owned by `format`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        match (codec, bytes.first()) {
            (VtCodec::H264, Some(b)) => match b & 0x1f {
                7 => sps.push(bytes),
                8 => pps.push(bytes),
                _ => {}
            },
            (VtCodec::Hevc | VtCodec::HevcMain10, Some(b)) => match (b >> 1) & 0x3f {
                32 => vps.push(bytes),
                33 => sps.push(bytes),
                34 => pps.push(bytes),
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    let complete = !sps.is_empty() && !pps.is_empty() && (codec == VtCodec::H264 || !vps.is_empty());
    if !complete {
        return Err("the format description lacks parameter sets".into());
    }
    let hvcc = if codec != VtCodec::H264 { hvcc_record(&format) } else { None };
    Ok(ParamSets { vps, sps, pps, hvcc })
}

/// One compressed frame: its bytes, key flag and timestamps (and, once, the parameter sets).
fn read_packet(sample: &CMSampleBuffer, shared: &Shared) -> Result<VtPacket, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let block = unsafe { sample.data_buffer() }.ok_or("compressed frame without data")?;
    // SAFETY: `block` is a valid block buffer (retained above).
    let len = unsafe { block.data_length() };
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(format!("compressed frame of {len} bytes"));
    }
    let mut data = vec![0u8; len];
    let dest = NonNull::new(data.as_mut_ptr().cast::<c_void>()).ok_or("empty frame buffer")?;
    // SAFETY: `dest` points to `len` writable bytes, the buffer's own length.
    let status = unsafe { block.copy_data_bytes(0, len, dest) };
    if status != 0 {
        return Err(format!("cannot copy a compressed frame ({status})"));
    }
    // SAFETY: valid sample buffer, see above.
    let (pts, dts) = unsafe { (sample.presentation_time_stamp(), sample.decode_time_stamp()) };
    let pts = ticks(pts, shared.timescale).ok_or("compressed frame without a presentation time")?;
    let dts = ticks(dts, shared.timescale).unwrap_or(pts);
    let key = is_sync(&data, shared.codec)?;
    {
        let mut params = shared.params.lock().unwrap_or_else(PoisonError::into_inner);
        // Every key frame may bring new ones, and the movie holds only the first.
        if key || params.is_none() {
            let now = read_param_sets(sample, shared.codec)?;
            if params.as_ref().is_some_and(|first| *first != now) {
                return Err("the parameter sets changed in mid-stream".into());
            }
            *params = Some(now);
        }
    }
    Ok(VtPacket { data, key, pts, dts })
}

/// The output callback. Never unwinds: panics are caught and reported as a failed frame.
unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` the session was created with; it lives in an `Arc` owned by
    // the `Session`, which invalidates the session (no more callbacks) before freeing it.
    let shared = unsafe { &*(refcon as *const Shared) };
    // A failed job never publishes another packet. The session still
    // completes and invalidates normally, including on cancellation.
    if shared.failure.get().is_some() {
        return;
    }
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if status != 0 {
            return Err(format!("VideoToolbox encode error {status}"));
        }
        if flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return Err("VideoToolbox dropped a frame".into());
        }
        let Some(sample) = NonNull::new(sample) else {
            return Err("VideoToolbox returned no data for a frame".into());
        };
        // SAFETY: VideoToolbox passes a valid sample buffer that stays alive for the duration of
        // the callback; we only borrow it here.
        let sample = unsafe { sample.as_ref() };
        read_packet(sample, shared)
    }));
    shared.push(result.unwrap_or_else(|_| Err("panic while reading a compressed frame".into())));
}

/// A successful fill must hand an unlocked buffer to VT. On an early
/// return, still unlock exactly once without losing the original error.
struct Locked<F: FnOnce() -> i32>(Option<F>);

impl<F: FnOnce() -> i32> Locked<F> {
    fn finish(mut self) -> Result<(), String> {
        let unlock = self.0.take().ok_or("missing input buffer unlock")?;
        let status = unlock();
        if status != 0 {
            return Err(format!("cannot unlock the input buffer ({status})"));
        }
        Ok(())
    }
}

impl<F: FnOnce() -> i32> Drop for Locked<F> {
    fn drop(&mut self) {
        if let Some(unlock) = self.0.take() {
            let _ = unlock();
        }
    }
}

/// Validate even a buffer returned by the prepared session's own pool.
/// A live session checks its first allocation before acknowledging open.
fn fill(pb: &CVImageBuffer, config: VtConfig, mut input: Option<Input<'_>>) -> Result<Import, String> {
    if CVPixelBufferGetPixelFormatType(pb) != pixel_format(config.codec)
        || CVPixelBufferGetPlaneCount(pb) != 2
        || CVPixelBufferGetWidth(pb) != config.width as usize
        || CVPixelBufferGetHeight(pb) != config.height as usize
    {
        return Err("CoreVideo did not supply the requested video-range pixel format and size".into());
    }
    let picture = Picture::from(config);
    // SAFETY: `pb` is a valid pixel buffer (the caller holds it retained).
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags(0)) } != 0 {
        return Err("cannot lock the input buffer".into());
    }
    let lock = Locked(Some(|| {
        // SAFETY: the matching lock succeeded with the same flags. The
        // guard borrows pb and invokes this closure once, after plane use.
        unsafe { CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags(0)) }
    }));
    let mut copied = Import::default();
    for i in 0..2 {
        let base = CVPixelBufferGetBaseAddressOfPlane(pb, i) as *mut u8;
        if base.is_null() {
            return Err(format!("plane {i} of the input buffer is not mapped"));
        }
        let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, i);
        let len = picture.span(i, CVPixelBufferGetWidthOfPlane(pb, i), CVPixelBufferGetHeightOfPlane(pb, i), stride)?;
        if let Some(input) = input.as_mut() {
            // SAFETY: the fresh buffer is locked for writing. The checked span ends
            // at the last active byte and fits in isize::MAX. Only one plane is
            // borrowed at a time and the slice dies before the lock is released.
            let data = unsafe { std::slice::from_raw_parts_mut(base, len) };
            copied.add(picture.fill_plane(i, stride, data, input)?);
        }
    }
    lock.finish()?;
    Ok(copied)
}

fn source_attributes(config: VtConfig) -> CFRetained<CFDictionary<CFString, CFType>> {
    let (codec, w, h) = (config.codec, config.width, config.height);
    let (pf, cw, ch) = (CFNumber::new_i32(pixel_format(codec) as i32), CFNumber::new_i32(w as i32), CFNumber::new_i32(h as i32));
    let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    // SAFETY: reading immutable framework constants.
    let (pf_key, w_key, h_key, io_key): (&CFString, &CFString, &CFString, &CFString) =
        unsafe { (kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey) };
    CFDictionary::<CFString, CFType>::from_slices(&[pf_key, w_key, h_key, io_key], &[pf.as_ref(), cw.as_ref(), ch.as_ref(), io.as_ref()])
}

fn pool_limit(count: i32) -> CFRetained<CFDictionary<CFString, CFType>> {
    // SAFETY: immutable CoreVideo key with static lifetime.
    let key = unsafe { kCVPixelBufferPoolAllocationThresholdKey };
    CFDictionary::from_slices(&[key], &[CFNumber::new_i32(count).as_ref()])
}

fn pooled_buffer(pool: &CVPixelBufferPool, limit: Option<&CFDictionary<CFString, CFType>>) -> Result<Option<CFRetained<CVImageBuffer>>, String> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: pool is retained by the session owner, limit contains a CFString
    // and CFNumber, and raw is writable for the duration of either call.
    let status = unsafe {
        if let Some(limit) = limit {
            CVPixelBufferPool::create_pixel_buffer_with_aux_attributes(None, pool, Some(limit.as_ref()), NonNull::from(&mut raw))
        } else {
            CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut raw))
        }
    };
    if limit.is_some() && status == kCVReturnWouldExceedAllocationThreshold {
        return Ok(None);
    }
    // SAFETY: raw and status come from the same pool creation call above.
    let buffer = unsafe { created_buffer(status, raw) }?;
    if limit.is_some() && CVPixelBufferGetIOSurface(Some(&buffer)).is_none() {
        return Err("the VT pool supplied a buffer without IOSurface backing".into());
    }
    Ok(Some(buffer))
}

/// # Safety
/// Pass the status and out-pointer from the same CoreVideo buffer creation.
unsafe fn created_buffer(status: i32, raw: *mut CVImageBuffer) -> Result<CFRetained<CVImageBuffer>, String> {
    let raw = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| format!("cannot allocate an input buffer ({status})"))?;
    // SAFETY: both CoreVideo creation paths return a retained (+1) buffer on success.
    Ok(unsafe { CFRetained::from_raw(raw) })
}

/// A hardware H.264 or HEVC encoder: feed pictures, collect compressed frames (in presentation
/// order, which is decoding order since nothing is reordered).
pub struct VtEncoder {
    session: Session,
    config: VtConfig,
    pool: Option<CFRetained<CVPixelBufferPool>>,
    attrs: CFRetained<CFDictionary<CFString, CFType>>,
    queue: Queue,
    pressure: Pressure,
    imported: Import,
    fill_time: Duration,
    last_reply: Option<Instant>,
    limit: Option<CFRetained<CFDictionary<CFString, CFType>>>,
    // Immutable while retained. Release before the next pool acquisition.
    previous: Option<CFRetained<CVImageBuffer>>,
    submitted: u64,
    returned: u64,
}

// SAFETY: the session and its callback state are `Send` (see `Session`); the dictionary of source
// buffer attributes is never mutated after creation and CoreFoundation dictionaries and
// CoreVideo pixel buffer pools are thread-safe. A retained source has no active base-address
// lock and is only submitted for reading. The encoder is used by one thread at a time
// (`&mut self`), so moving it to another thread (the export job's) is sound.
unsafe impl Send for VtEncoder {}

fn set_value(session: &VTCompressionSession, key: &CFString, value: &CFType) -> i32 {
    // SAFETY: the session is valid, and both the key string and value live through this call.
    unsafe { VTSessionSetProperty(session.as_ref(), key, Some(value)) }
}

/// Fail with the property's name when VideoToolbox refuses it.
fn require(status: i32, what: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("VideoToolbox refused {what} ({status})")) }
}

impl VtEncoder {
    /// Create a session, or say why this machine cannot take this configuration.
    pub fn new(config: VtConfig, queue: Queue) -> Result<VtEncoder, String> {
        let (w, h) = (config.width, config.height);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
            return Err(format!("picture size {w}x{h}"));
        }
        if !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            // 4:2:0 video crops in units of two samples: an odd size would come out one sample smaller
            return Err(format!("odd picture size {w}x{h}"));
        }
        if config.timescale == 0 || config.frame_duration == 0 || config.timescale > i32::MAX as u32 {
            return Err("invalid frame rate".into());
        }
        let queue = queue.for_picture(Picture::from(config).wire_bytes())?;
        if let Some(n) = config.lookahead_frames
            && !matches!(queue, Queue::Fixed(depth) if depth >= n)
        {
            return Err("VT lookahead requires a fixed async depth at least as large as the requested window".into());
        }
        let codec = config.codec;
        let shared = Arc::new(Shared::new(codec, config.timescale));

        // SAFETY: reading immutable framework constants.
        let require_key: &CFString = unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[require_key], &[CFBoolean::new(true).as_ref()]);

        let attrs = source_attributes(config);
        let mut out: *mut VTCompressionSession = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call (VideoToolbox copies what it keeps); the
        // callback's refcon points into `shared`, which the returned `Session` keeps alive until
        // the session is invalidated.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                w as i32,
                h as i32,
                match codec {
                    VtCodec::H264 => kCMVideoCodecType_H264,
                    VtCodec::Hevc | VtCodec::HevcMain10 => kCMVideoCodecType_HEVC,
                },
                Some(spec.as_ref()),
                Some(attrs.as_ref()),
                None,
                Some(output_callback),
                Arc::as_ptr(&shared).cast_mut().cast(),
                NonNull::from(&mut out),
            )
        };
        let session = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| format!("VTCompressionSessionCreate failed ({status})"))?;
        // SAFETY: a created session is returned retained (+1); `CFRetained` takes that reference over.
        let session = Session { session: unsafe { CFRetained::from_raw(session) }, shared, drained: false };
        Self::configure(&session.session, &config)?;
        // SAFETY: the session is valid. Preparing allocates the encoder's resources now, so a
        // configuration the hardware cannot take fails here and not on the first frame.
        require(unsafe { session.session.prepare_to_encode_frames() }, "to prepare the encoder")?;
        // SAFETY: the session is valid; the pool (if any) is returned retained.
        let pool = unsafe { session.session.pixel_buffer_pool() };
        let limit = queue.threshold().map(pool_limit);
        if limit.is_some() && pool.is_none() {
            return Err("the requested VT queue requires a session pixel buffer pool".into());
        }
        let encoder = VtEncoder {
            session,
            config,
            pool,
            attrs,
            queue,
            pressure: Pressure::new(queue),
            imported: Import::default(),
            fill_time: Duration::ZERO,
            last_reply: None,
            limit,
            previous: None,
            submitted: 0,
            returned: 0,
        };
        encoder.confirm()?;
        let buffer = encoder.new_buffer(&mut Wait::default())?;
        fill(&buffer, config, None)?;
        Ok(encoder)
    }

    /// Recheck after trial output too, in case the encoder settled on a
    /// different format or rate once pictures actually reached the hardware.
    pub fn confirm(&self) -> Result<(), String> {
        self.check().map_err(|why| match self.settings().ok().and_then(|all| all.describe()) {
            Some(settings) => format!("{why} [{settings}]"),
            None => why,
        })
    }

    /// Read back every requested property, and a few the driver chose alone.
    /// A difference is reported here and only refused by `confirm`.
    pub fn settings(&self) -> Result<Settings, String> {
        let mut all = Settings::default();
        for request in requests(&self.config)? {
            let (status, actual) = self.copy_property(&request.key);
            let wanted = match (request.name, self.config.max_bytes) {
                ("DataRateLimits", Some(bytes)) => serde_json::json!([bytes, 1]),
                _ => plain(&request.value),
            };
            // Only the entire rate-window array needs CF equality. Preserve
            // the actual scalar type and precision in every other readback.
            let actual = actual.map(|v| {
                if request.name == "DataRateLimits" && *v == *request.value {
                    wanted.clone()
                } else {
                    plain(&v)
                }
            });
            all.add(request.name, Some(wanted), status, actual);
        }
        for name in OBSERVED {
            if !all.has(name) {
                let (status, actual) = self.copy_property(&CFString::from_str(name));
                all.add(name, None, status, actual.map(|v| plain(&v)));
            }
        }
        Ok(all)
    }

    fn check(&self) -> Result<(), String> {
        if !self.uses_hardware() {
            return Err("VideoToolbox did not give a hardware encoder".into());
        }
        // SAFETY: reading immutable framework constants.
        let (profile_key, reorder, open_gop, keyint) = unsafe {
            (
                kVTCompressionPropertyKey_ProfileLevel,
                kVTCompressionPropertyKey_AllowFrameReordering,
                kVTCompressionPropertyKey_AllowOpenGOP,
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
            )
        };
        let expected: &CFType = profile(self.config.codec).as_ref();
        if self.property(profile_key).as_deref() != Some(expected) {
            return Err(format!("VideoToolbox did not confirm the {} profile", self.config.codec.names().1));
        }
        for key in [reorder, open_gop] {
            if self.property(key).and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool)) != Some(false) {
                return Err("VideoToolbox did not confirm closed GOPs without reordering".into());
            }
        }
        let actual = self.property(keyint).and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64());
        if actual != Some(f64::from(self.config.keyframe_interval)) {
            return Err("VideoToolbox did not confirm the keyframe interval".into());
        }
        if self.config.prefer_quality() {
            // SAFETY: reading an immutable framework constant.
            let realtime = unsafe { kVTCompressionPropertyKey_RealTime };
            let speed = speed_key();
            for (key, name) in [(realtime, "RealTime"), (&*speed, "PrioritizeEncodingSpeedOverQuality")] {
                let actual = self.property(key).and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
                if actual != Some(false) {
                    return Err(format!("VideoToolbox did not confirm {name}=false (read back {actual:?})"));
                }
            }
        }
        for (name, expected) in analysis_properties(self.config) {
            let actual = self.property(&CFString::from_str(name)).and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64());
            if actual != Some(f64::from(expected)) {
                return Err(format!("VideoToolbox did not confirm {name}={expected} (read back {actual:?})"));
            }
        }
        if let Some(qp) = self.config.max_frame_qp {
            let actual = self.property(&maximum_qp_key()).and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64());
            if actual != Some(f64::from(qp)) {
                return Err(format!("VideoToolbox did not confirm maximum frame QP {qp} (read back {actual:?})"));
            }
            for (key, value, name) in Self::colour_properties() {
                if self.property(key).as_deref() != Some(value.as_ref()) {
                    return Err(format!("VideoToolbox did not confirm {name}"));
                }
            }
        }
        self.confirm_rate()
    }

    // Try every property before failing. One run on a machine then names
    // everything its driver refuses, and the session is discarded anyway.
    fn configure(session: &VTCompressionSession, c: &VtConfig) -> Result<(), String> {
        let mut refused = Vec::new();
        for request in requests(c)? {
            let status = set_value(session, &request.key, &request.value);
            if status != 0 {
                refused.push(format!("{} ({status})", request.name));
            }
        }
        if refused.is_empty() { Ok(()) } else { Err(format!("VideoToolbox refused {}", refused.join(", "))) }
    }

    // Setters may succeed and preparation may still change or supersede an earlier
    // property. Check the final combination on every probe, trial and live session.
    fn confirm_rate(&self) -> Result<(), String> {
        let number = |key: &CFString| self.property(key).and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64());
        // SAFETY: reading immutable framework constants.
        let (fps, average, limits) =
            unsafe { (kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_DataRateLimits) };
        if !confirmed(number(fps), self.config.fps()) {
            return Err(format!("VideoToolbox did not confirm {} / {} fps", self.config.timescale, self.config.frame_duration));
        }
        match self.config.target {
            Target::AverageBps(bps) => {
                let actual = number(average);
                if actual != Some(f64::from(bps)) {
                    return Err(format!("VideoToolbox did not confirm {bps} bits/s (read back {actual:?})"));
                }
            }
            Target::QualityPermille(q) => {
                let actual = number(&quality_key());
                if !confirmed(actual, f64::from(q) / 1000.0) {
                    return Err(format!("VideoToolbox did not confirm quality {q}/1000 (read back {actual:?})"));
                }
            }
        }
        if let Some(bytes) = self.config.max_bytes {
            // CFEqual on the entire array checks both numbers and rejects extra
            // windows. No unchecked cast of a driver-owned array or its elements.
            let expected = data_rate_limits(bytes);
            let expected: &CFType = &expected;
            if self.property(limits).as_deref() != Some(expected) {
                return Err(format!("VideoToolbox did not confirm a limit of {bytes} bytes in one second"));
            }
        }
        Ok(())
    }

    /// Exact quality jobs must also prove that no average took precedence.
    /// Legacy diagnostic launches only require the original Quality check.
    pub fn quality_readback(&self, q: u16) -> Result<u64, String> {
        let number = |key: &CFString| self.property(key).and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64());
        // SAFETY: reading an immutable framework constant.
        let average = unsafe { kVTCompressionPropertyKey_AverageBitRate };
        crate::rate::quality_bits(q, number(&quality_key()), number(average))
    }

    fn colour_properties() -> [(&'static CFString, &'static CFString, &'static str); 3] {
        // BT.709, like the pictures we convert: written to the stream's VUI
        // SAFETY: reading immutable framework constants.
        let (pk, tk, mk, pv, tv, mv): (&CFString, &CFString, &CFString, &CFString, &CFString, &CFString) = unsafe {
            (
                kVTCompressionPropertyKey_ColorPrimaries,
                kVTCompressionPropertyKey_TransferFunction,
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
                kCVImageBufferTransferFunction_ITU_R_709_2,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            )
        };
        [(pk, pv, "Rec. 709 colour"), (tk, tv, "Rec. 709 transfer"), (mk, mv, "Rec. 709 matrix")]
    }

    /// Whether VideoToolbox says this session runs on a hardware encoder. The session is created
    /// with one required, so it should always hold; asking (and testing it) means a requirement
    /// dropped by accident could never turn into a silent software encode.
    pub fn uses_hardware(&self) -> bool {
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder };
        self.property(key).is_some_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool))
    }

    fn property(&self, key: &CFString) -> Option<CFRetained<CFType>> {
        self.copy_property(key).1
    }

    fn copy_property(&self, key: &CFString) -> (i32, Option<CFRetained<CFType>>) {
        let mut value: *mut CFType = std::ptr::null_mut();
        // SAFETY: the session is valid and `value` is a valid out-pointer for the CFTypeRef the
        // property is copied to (returned retained, +1); it stays null when the call fails.
        let status = unsafe { VTSessionCopyProperty(self.session.session.as_ref(), key, None, (&raw mut value).cast()) };
        // SAFETY: a copied property is returned retained (+1); `CFRetained` takes that reference over.
        let value = NonNull::new(value).filter(|_| status == 0).map(|v| unsafe { CFRetained::from_raw(v) });
        (status, value)
    }

    /// The stream's parameter sets, known once the first compressed frame came out.
    pub fn parameter_sets(&self) -> Option<ParamSets> {
        self.session.shared.params.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn delay(&self) -> u64 {
        self.queue.delay()
    }

    pub fn import_receipt(&self) -> serde_json::Value {
        self.imported.receipt(self.fill_time)
    }

    pub fn queue_receipt(&self, tail: u64, drain: Duration) -> Option<serde_json::Value> {
        self.limit.as_ref().map(|_| self.pressure.receipt(tail, drain))
    }

    fn new_buffer(&self, wait: &mut Wait) -> Result<CFRetained<CVImageBuffer>, String> {
        if let Some(pool) = &self.pool {
            return acquire(
                self.returned..self.submitted,
                || pooled_buffer(pool, self.limit.as_deref()),
                || self.ready(),
                |index| {
                    self.session.shared.check()?;
                    let until = index.map(|i| self.timestamp(i)).transpose()?.unwrap_or_else(invalid_time);
                    let start = Instant::now();
                    // SAFETY: this is the live session. No callback lock or source reference is held.
                    require(unsafe { self.session.session.complete_frames(until) }, "to relieve IOSurface pool pressure")?;
                    wait.pool = wait.pool.saturating_add(start.elapsed());
                    wait.prefix |= index.is_some();
                    wait.full |= index.is_none();
                    Ok(())
                },
            );
        }
        // Only the legacy mode permits individual allocations.
        let mut raw = std::ptr::null_mut();
        // SAFETY: attrs contains CF types and raw is a valid out-pointer.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                self.config.width as usize,
                self.config.height as usize,
                pixel_format(self.config.codec),
                Some(self.attrs.as_ref()),
                NonNull::from(&mut raw),
            )
        };
        // SAFETY: raw and status come from the same CVPixelBufferCreate call above.
        unsafe { created_buffer(status, raw) }
    }

    fn ready(&self) -> u64 {
        self.session.shared.out.lock().unwrap_or_else(PoisonError::into_inner).len() as u64
    }

    fn timestamp(&self, index: u64) -> Result<CMTime, String> {
        Ok(cm_time(frame_ticks(index, self.config.frame_duration)?, self.config.timescale))
    }

    /// Submit picture number `index` and return the compressed frames that came out meanwhile.
    pub fn encode(&mut self, index: u64, input: Input<'_>) -> Result<Vec<VtPacket>, String> {
        let result = self.submit(index, input);
        if let Err(why) = &result {
            self.abort(why);
        }
        result
    }

    /// The protocol only permits cancellation or close after a job error.
    /// Drop our repeat reference, leaving any in-flight VT retains alone.
    pub fn abort(&mut self, why: &str) {
        self.previous = None;
        self.session.shared.failure.get_or_init(|| why.to_owned());
    }

    fn submit(&mut self, index: u64, input: Input<'_>) -> Result<Vec<VtPacket>, String> {
        if self.session.drained {
            return Err("cannot submit after VideoToolbox drain".into());
        }
        if index != self.submitted {
            return Err(format!("expected input frame {}, got {index}", self.submitted));
        }
        self.session.shared.check()?;
        let pts = self.timestamp(index)?;
        let mut wait = Wait::default();
        let retain = matches!(input, Input::Surface(_) | Input::Repeat);
        let buffer = match input {
            Input::Repeat => self.previous.take().ok_or("no retained surface in this job")?,
            fresh => {
                // Holding the last reference through new_buffer could exhaust
                // a bounded pool even after completing every pending frame.
                self.previous = None;
                let buffer = self.new_buffer(&mut wait)?;
                // Relieving pool pressure can itself have run callbacks.
                self.session.shared.check()?;
                // Include frame zero. Pool acquisition, retained repeats and
                // encoder submission are outside the locked-buffer fill.
                let start = Instant::now();
                let copied = fill(&buffer, self.config, Some(fresh))?;
                self.fill_time = self.fill_time.saturating_add(start.elapsed());
                self.imported.add(copied);
                buffer
            }
        };
        self.session.shared.check()?;
        let duration = cm_time(i64::from(self.config.frame_duration), self.config.timescale);
        let mut flags = VTEncodeInfoFlags(0);
        let start = self.last_reply.map(|_| Instant::now());
        // SAFETY: the session and buffer are valid (VideoToolbox retains the buffer as long as it
        // needs it). The flags out-pointer is writable for the duration of the call.
        let status = unsafe { self.session.session.encode_frame(&buffer, pts, duration, None, std::ptr::null_mut(), &mut flags) };
        if let Some(at) = start {
            wait.submit = at.elapsed();
        }
        if status != 0 {
            return Err(format!("VTCompressionSessionEncodeFrame failed ({status})"));
        }
        if flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return Err(format!("VideoToolbox dropped frame {index} at submission"));
        }
        // VT keeps its own reference as long as needed. Defer publishing
        // the helper's immutable repeat source until this batch succeeds.
        let previous = retain.then_some(buffer);
        self.submitted += 1;
        self.session.shared.check()?;
        // Count callbacks before deciding to block. Never hold this mutex across a VT call.
        let target = self.pressure.target();
        let ready = if self.limit.is_some() && target.required(self.submitted).is_some() { self.ready() } else { 0 };
        if let Some(i) = target.force_through(self.submitted, self.returned + ready) {
            let until = self.timestamp(i)?;
            let start = self.last_reply.map(|_| Instant::now());
            // SAFETY: the session is valid.
            require(unsafe { self.session.session.complete_frames(until) }, "to finish earlier frames")?;
            wait.forced = start.map(|at| at.elapsed());
        }
        let packets = self.drain()?;
        target.check(self.submitted, self.returned)?;
        if self.submitted == 1 {
            self.confirm()?;
        }
        if self.limit.is_some() {
            let now = Instant::now();
            if let Some(last) = self.last_reply.replace(now) {
                let pending = self.pending();
                self.pressure.observe(now.saturating_duration_since(last), packets.len() as u64, pending, wait);
            }
        }
        self.previous = previous;
        Ok(packets)
    }

    /// Finish every pending frame and return them.
    pub fn flush(&mut self) -> Result<Vec<VtPacket>, String> {
        if self.session.drained {
            return Err("VideoToolbox session already drained".into());
        }
        self.previous = None;
        // SAFETY: the session is valid; an invalid time means "all pending frames".
        require(unsafe { self.session.session.complete_frames(invalid_time()) }, "to finish the pending frames")?;
        self.session.drained = true;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<VtPacket>, String> {
        let packets = self.session.shared.take()?;
        self.returned =
            validate_batch(self.returned..self.submitted, self.config.frame_duration, packets.iter().map(|p| (p.pts, p.dts, p.key)), self.session.drained)?;
        Ok(packets)
    }

    /// Pictures submitted whose compressed frames have not been returned.
    pub fn pending(&self) -> u64 {
        self.submitted.saturating_sub(self.returned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate::Launch;

    #[test]
    fn failed_unlock_blocks_handoff_and_never_retries_on_drop() {
        for (filled, status) in [(true, 0), (true, -1), (false, 0), (false, -1)] {
            let mut calls = 0;
            let result = {
                let lock = Locked(Some(|| {
                    calls += 1;
                    status
                }));
                if filled { lock.finish() } else { Err("bad plane".to_string()) }
            };
            assert_eq!(calls, 1);
            assert_eq!(result.is_ok(), filled && status == 0);
            if !filled {
                assert_eq!(result.unwrap_err(), "bad plane");
            }
        }
    }

    #[test]
    fn callback_failure_disqualifies_the_whole_batch_and_survives_drain() {
        let shared = Shared::new(VtCodec::H264, 30);
        let packet = || VtPacket { data: vec![1], key: true, pts: 0, dts: 0 };
        shared.push(Ok(packet()));
        shared.push(Err("first".into()));
        shared.push(Err("later".into()));
        assert_eq!(shared.check().unwrap_err(), "first");
        assert_eq!(shared.take().unwrap_err(), "first");
        // A callback already in progress when the error arrived can still finish.
        shared.push(Ok(packet()));
        assert_eq!(shared.take().unwrap_err(), "first");
    }

    #[test]
    fn repeated_idrs_keep_one_surface_until_replacement_or_failure() -> Result<(), String> {
        for codec in [VtCodec::H264, VtCodec::HevcMain10] {
            let mut config = Launch::Legacy(None).probe(codec).unwrap();
            config.keyframe_interval = 1;
            let mut encoder = match VtEncoder::new(config, Queue::Fixed(1)) {
                Ok(encoder) => encoder,
                Err(reason) => {
                    eprintln!("{codec:?} all-IDR hardware session unavailable: {reason}");
                    continue;
                }
            };
            let picture = Picture::from(config);
            let row = config.width as usize * if codec.depth() == 10 { 2 } else { 1 };
            let planar = picture.grey();
            let mut wire = vec![0; planar.len()];
            let (y, uv) = wire.split_at_mut(row * config.height as usize);
            picture.pack(0, row, y, &planar)?;
            picture.pack(1, row, uv, &planar)?;
            let mut packets = encoder.encode(0, Input::Surface(&mut wire.as_slice()))?;
            let held = encoder.previous.clone().unwrap();
            let imported = encoder.import_receipt();
            wire[1] ^= 0x40;
            packets.extend(encoder.encode(1, Input::Repeat)?);
            assert!(std::ptr::eq(&*held, encoder.previous.as_deref().unwrap()));
            assert_eq!(encoder.import_receipt(), imported);
            packets.extend(encoder.encode(2, Input::Surface(&mut wire.as_slice()))?);
            assert!(!std::ptr::eq(&*held, encoder.previous.as_deref().unwrap()));
            drop(held);
            assert!(packets.len() >= 2 && packets.iter().all(|packet| packet.key));
            encoder.session.shared.push(Err("delayed failure".into()));
            let mut untouched = wire.as_slice();
            assert_eq!(encoder.encode(3, Input::Surface(&mut untouched)).unwrap_err(), "delayed failure");
            assert_eq!(untouched.len(), wire.len());
            assert!(encoder.previous.is_none());
            assert!(encoder.encode(3, Input::Repeat).is_err());
            assert_eq!(encoder.submitted, 3);
            drop(encoder);

            let mut next = VtEncoder::new(config, Queue::Fixed(1))?;
            next.encode(0, Input::Surface(&mut wire.as_slice()))?;
            next.encode(1, Input::Planar(&mut planar.as_slice()))?;
            assert!(next.previous.is_none());
            assert!(next.encode(2, Input::Repeat).is_err());
        }
        Ok(())
    }

    // Exercise a real CoreVideo pool even on runners without a hardware codec.
    #[test]
    fn only_recycle_released_iosurfaces_under_pressure() {
        for codec in [VtCodec::H264, VtCodec::HevcMain10] {
            for (width, height) in [(128, 72), (3840, 2160)] {
                exercise_pool(codec, width, height);
            }
        }
    }

    fn exercise_pool(codec: VtCodec, width: u32, height: u32) {
        let mut config = Launch::Legacy(None).probe(codec).unwrap();
        (config.width, config.height) = (width, height);
        let attrs = source_attributes(config);
        let mut raw = std::ptr::null_mut();
        // SAFETY: the attributes contain the same CF types used to create a session.
        // The out-pointer stays writable throughout pool creation.
        let status = unsafe { CVPixelBufferPool::create(None, None, Some(attrs.as_ref()), NonNull::from(&mut raw)) };
        assert_eq!(status, 0);
        // SAFETY: a successful Create returns a retained pool.
        let pool = unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) };
        let queue = Queue::parse(Some("1")).unwrap();
        let limit = pool_limit(queue.threshold().unwrap());
        let take = || pooled_buffer(&pool, Some(&limit));
        let id = |buffer: &CVImageBuffer| CVPixelBufferGetIOSurface(Some(buffer)).unwrap().id();
        let held = take().unwrap().unwrap();
        let next = take().unwrap().unwrap();
        let free_id = id(&next);
        assert_ne!(id(&held), free_id);
        assert!(take().unwrap().is_none());
        let mut next = Some(next);
        let recycled = acquire(
            0..1,
            take,
            || 0,
            |_| {
                drop(next.take().unwrap());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(id(&recycled), free_id);
        fill(&recycled, config, Some(Input::Planar(&mut Picture::from(config).grey().as_slice()))).unwrap();
        assert!(take().unwrap().is_none());
        assert_ne!(id(&held), id(&recycled));

        // A third source lets us simulate a retained surface plus two
        // pending inputs. Only the older input may be recycled.
        let limit = pool_limit(Queue::parse(Some("2")).unwrap().threshold().unwrap());
        let take = || pooled_buffer(&pool, Some(&limit));
        let younger = take().unwrap().unwrap();
        let mut oldest = Some(recycled);
        let fresh = acquire(
            8..10,
            take,
            || 0,
            |until| {
                assert_eq!(until, Some(8));
                drop(oldest.take().unwrap());
                Ok(())
            },
        )
        .unwrap();
        assert!(oldest.is_none());
        assert_eq!(id(&fresh), free_id);
        assert_ne!(id(&fresh), id(&younger));
        assert_ne!(id(&fresh), id(&held));
        assert!(take().unwrap().is_none());
        eprintln!("CoreVideo {codec:?} {width}x{height} recycled only the released surface");
    }
}
