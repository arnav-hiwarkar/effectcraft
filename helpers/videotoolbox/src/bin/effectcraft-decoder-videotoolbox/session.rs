//! The VideoToolbox decompression session: the only module of this program with `unsafe` code.
//!
//! Adapted from FilmCraft (<https://github.com/storytold/filmcraft>, commit 7e11b76f2d68,
//! `crates/platform/src/videotoolbox.rs`, MIT OR Apache-2.0) and reduced to what the movie reader
//! admits: progressive 4:2:0 H.264 or HEVC without reordering, limited range, from an IDR.
//! Changed here: every picture is matched by its ordinal, hardware use is read back from the
//! session, and planes stay interleaved.
//!
//! A hardware decoder is *required*, so a machine without one is declined when the session opens.
//! The output callback runs on VideoToolbox's own thread, under `catch_unwind`.

use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags, CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMBlockBufferAssureMemoryNowFlag,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession, VTSessionCopyProperty,
    kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};

use crate::wire::{Codec, Job, pack};

/// Pictures submitted and not yet written out. Bounds the packed pictures held at once.
const IN_FLIGHT: usize = 4;
/// The movie reader ends the whole process after 12 seconds.
const PATIENCE: Duration = Duration::from_secs(5);

/// What the callback leaves for one picture: packed pixels, or nothing for an unwanted one.
type Slot = Option<Result<Vec<u8>, String>>;

/// State shared with the output callback (its `decompressionOutputRefCon`).
struct Shared<'a> {
    job: &'a Job<'a>,
    slots: Mutex<Vec<Slot>>,
    ready: Condvar,
    unexpected: AtomicBool,
}

impl Shared<'_> {
    fn put(&self, ordinal: usize, picture: Result<Vec<u8>, String>) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = slots.get_mut(ordinal) else {
            self.unexpected.store(true, Ordering::Release);
            self.ready.notify_all();
            return;
        };
        // A second answer for one picture means the pairing cannot be trusted.
        *slot = Some(if slot.is_some() { Err("VideoToolbox returned a picture twice".into()) } else { picture });
        self.ready.notify_all();
    }

    /// Wait for one submitted picture.
    fn take(&self, ordinal: usize) -> Result<Vec<u8>, String> {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let missing = |slots: &mut Vec<Slot>| !self.unexpected.load(Ordering::Acquire) && slots.get(ordinal).is_some_and(Option::is_none);
        let (mut slots, _) = self.ready.wait_timeout_while(slots, PATIENCE, missing).unwrap_or_else(PoisonError::into_inner);
        slots.get_mut(ordinal).and_then(Option::take).unwrap_or_else(|| Err("VideoToolbox did not return a picture in time".into()))
    }

    /// Every answer was taken, so none came twice.
    fn is_empty(&self) -> bool {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner).iter().all(Option::is_none) && !self.unexpected.load(Ordering::Acquire)
    }
}

/// A session with its callback state. Dropping it invalidates the session before the callback
/// state is freed.
struct Session<'a> {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    /// Pointed to by the session's callback record: must outlive `session`.
    shared: Box<Shared<'a>>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: the session is valid until released. Waiting lets a callback in flight finish and
        // invalidating guarantees none runs afterwards, so `shared` can be freed on return.
        unsafe {
            let _ = self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

/// Decode the run and pass each wanted picture to `emit` in order.
pub fn decode(job: &Job<'_>, mut emit: impl FnMut(usize, &[u8]) -> Result<(), String>) -> Result<(), String> {
    let session = Session::new(job)?;
    session.confirm_hardware()?;
    let mut samples = job.samples.iter().enumerate();
    for (ordinal, sample) in samples.by_ref().take(IN_FLIGHT - 1) {
        session.submit(sample, ordinal)?;
    }
    for ordinal in 0..job.samples.len() {
        // Keep the decoder busy while this picture is written out.
        if let Some((next, sample)) = samples.next() {
            session.submit(sample, next)?;
        }
        // Unwanted pictures are checked too: later ones are predicted from them.
        let picture = session.shared.take(ordinal)?;
        if job.wants(ordinal) {
            emit(ordinal, &picture)?;
        }
    }
    session.wait()?;
    if !session.shared.is_empty() {
        return Err("VideoToolbox returned a picture twice".into());
    }
    session.confirm_hardware()
}

impl<'a> Session<'a> {
    fn new(job: &'a Job<'a>) -> Result<Self, String> {
        let format = format_description(job)?;
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[key], &[CFBoolean::new(true).as_ref()]);
        let pixels = CFNumber::new_i32(pixel_format(job) as i32);
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kCVPixelBufferPixelFormatTypeKey };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[pixels.as_ref()]);
        let shared =
            Box::new(Shared { job, slots: Mutex::new(job.samples.iter().map(|_| None).collect()), ready: Condvar::new(), unexpected: AtomicBool::new(false) });
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(output_callback),
            decompressionOutputRefCon: (&raw const *shared).cast_mut().cast::<c_void>(),
        };
        let mut out: *mut VTDecompressionSession = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call (VideoToolbox copies the callback record). The
        // refcon points into `shared`, which the returned `Session` keeps until the session is
        // invalidated.
        let status = unsafe { VTDecompressionSession::create(None, &format, Some(spec.as_ref()), Some(attrs.as_ref()), &record, NonNull::from(&mut out)) };
        let session = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| format!("VideoToolbox declined the stream ({status})"))?;
        // SAFETY: a created session is returned retained (+1); `CFRetained` takes that reference over.
        let session = unsafe { CFRetained::from_raw(session) };
        Ok(Self { session, format, shared })
    }

    /// Submit one access unit. Its picture arrives through the callback.
    fn submit(&self, sample: &[u8], ordinal: usize) -> Result<(), String> {
        let buffer = sample_buffer(sample, ordinal as i64, &self.format)?;
        let mut info = VTDecodeInfoFlags(0);
        // SAFETY: the session and sample buffer are valid (VideoToolbox retains the sample buffer for
        // as long as it needs it). The frame refcon is not a pointer, it carries the ordinal.
        let status = unsafe {
            self.session.decode_frame(
                &buffer,
                VTDecodeFrameFlags::Frame_EnableAsynchronousDecompression,
                std::ptr::without_provenance_mut::<c_void>(ordinal),
                &mut info,
            )
        };
        if status != 0 || incomplete(info) {
            return Err(format!("VideoToolbox refused or dropped a picture ({status})"));
        }
        Ok(())
    }

    /// Wait until every submitted picture has been answered.
    fn wait(&self) -> Result<(), String> {
        // SAFETY: the session is valid.
        let status = unsafe { self.session.wait_for_asynchronous_frames() };
        if status == 0 { Ok(()) } else { Err(format!("VideoToolbox did not finish its pictures ({status})")) }
    }

    /// Requiring hardware is a request. Ask the live session what it uses.
    fn confirm_hardware(&self) -> Result<(), String> {
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder };
        let mut value: *mut CFType = std::ptr::null_mut();
        let session: &VTDecompressionSession = &self.session;
        // SAFETY: the session is valid and `value` is a valid out-pointer for the CFTypeRef the
        // property is copied to (returned retained, +1). It stays null when the call fails.
        let status = unsafe { VTSessionCopyProperty(session.as_ref(), key, None, (&raw mut value).cast()) };
        let value = NonNull::new(value).filter(|_| status == 0).ok_or("VideoToolbox did not say whether it uses hardware")?;
        // SAFETY: a copied property is returned retained (+1); `CFRetained` takes that reference over.
        let value = unsafe { CFRetained::from_raw(value) };
        if value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool) { Ok(()) } else { Err("VideoToolbox is not using hardware".into()) }
    }
}

/// Biplanar Y + interleaved CbCr, video range. Ten bits sit in the high bits of 16-bit words.
fn pixel_format(job: &Job<'_>) -> u32 {
    if job.ten { kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange } else { kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange }
}

fn incomplete(flags: VTDecodeInfoFlags) -> bool {
    flags.intersects(VTDecodeInfoFlags::FrameDropped | VTDecodeInfoFlags::SkippedLeadingFrameDropped | VTDecodeInfoFlags::FrameInterrupted)
}

// This clock identifies samples inside the peer. The host keeps the movie clock.
fn matches_ordinal(pts: CMTime, ordinal: usize) -> bool {
    let (value, scale, flags, epoch) = (pts.value, pts.timescale, pts.flags, pts.epoch);
    flags == CMTimeFlags::Valid && epoch == 0 && scale > 0 && i128::from(value) * 25 == ordinal as i128 * i128::from(scale)
}

/// The output callback. Never unwinds: panics are caught and reported as a failed picture.
unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    pts: CMTime,
    _duration: CMTime,
) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` the session was created with. It lives in a `Box` owned by the
    // `Session`, which invalidates the session (no more callbacks) before freeing it. It is only
    // shared, and its slots are behind a `Mutex`.
    let shared = unsafe { &*refcon.cast_const().cast::<Shared<'_>>() };
    let ordinal = frame_refcon.addr();
    let picture = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if status != 0 {
            return Err(format!("VideoToolbox decode error {status}"));
        }
        // An interrupted picture is decoded only in part.
        if incomplete(flags) || !matches_ordinal(pts, ordinal) {
            return Err("VideoToolbox dropped, interrupted or mistimed a picture".into());
        }
        let image = NonNull::new(image).ok_or("VideoToolbox returned no picture")?;
        // SAFETY: VideoToolbox passes a valid image buffer that stays alive for the duration of the
        // callback. It is only borrowed here.
        let image = unsafe { image.as_ref() };
        read_picture(image, shared.job, shared.job.wants(ordinal))
    }));
    shared.put(ordinal, picture.unwrap_or_else(|_| Err("panic while reading a decoded picture".into())));
}

/// Unlocks a pixel buffer's base address when dropped.
struct Locked<'a>(&'a CVImageBuffer);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: `read_picture` locked the buffer with the same flags, and it is still borrowed.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// Check a decoded buffer and, if it is wanted, copy it out as packed NV12 or P010.
fn read_picture(image: &CVImageBuffer, job: &Job<'_>, wanted: bool) -> Result<Vec<u8>, String> {
    if CVPixelBufferGetPixelFormatType(image) != pixel_format(job) || CVPixelBufferGetPlaneCount(image) != 2 {
        return Err("unexpected decoded pixel format".into());
    }
    // The reader admits only streams whose picture starts at the coded origin. A buffer of the
    // coded size has padding on the right and below, at most one 64-sample block.
    let fits = |actual: usize, size: usize| (size..=size.next_multiple_of(64)).contains(&actual);
    if !fits(CVPixelBufferGetWidth(image), job.width) || !fits(CVPixelBufferGetHeight(image), job.height) {
        return Err("unexpected decoded picture size".into());
    }
    if !wanted {
        return Ok(Vec::new());
    }
    // SAFETY: `image` is a valid pixel buffer for the duration of this call (see the callback).
    if unsafe { CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return Err("cannot lock the decoded picture".into());
    }
    let lock = Locked(image);
    let mut out = Vec::with_capacity(job.picture());
    for (i, rows) in [job.height, job.height / 2].into_iter().enumerate() {
        let base = CVPixelBufferGetBaseAddressOfPlane(image, i).cast_const().cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRowOfPlane(image, i);
        let row = job.row();
        let columns = if i == 0 { job.width } else { job.width / 2 };
        if base.is_null()
            || CVPixelBufferGetWidthOfPlane(image, i) < columns
            || CVPixelBufferGetHeightOfPlane(image, i) < rows
            || stride < row
            || stride.checked_mul(rows).is_none_or(|n| n > isize::MAX as usize)
        {
            return Err("decoded plane cannot cover the visible rectangle".into());
        }
        for y in 0..rows {
            // SAFETY: the lock keeps this plane mapped. The checked geometry
            // covers each active row. Never borrow uninitialized stride padding.
            let active = unsafe { std::slice::from_raw_parts(base.add(y * stride), row) };
            pack(&mut out, active, row, row, 1)?;
        }
    }
    drop(lock);
    Ok(out)
}

/// The stream's format from its parameter sets (four-byte NAL lengths).
fn format_description(job: &Job<'_>) -> Result<CFRetained<CMFormatDescription>, String> {
    let mut sizes: Vec<usize> = job.sets.iter().map(|s| s.len()).collect();
    let mut sets = job.sets.iter().map(|s| NonNull::new(s.as_ptr().cast_mut())).collect::<Option<Vec<_>>>().ok_or("empty parameter set")?;
    let count = sets.len();
    let sets = NonNull::new(sets.as_mut_ptr()).ok_or("no parameter sets")?;
    let sizes = NonNull::new(sizes.as_mut_ptr()).ok_or("no parameter sets")?;
    let mut out: *const CMFormatDescription = std::ptr::null();
    // SAFETY: `sets` and `sizes` hold `count` valid (pointer, size) pairs into `job.sets`, which
    // outlive the call. CoreMedia only reads them and copies the parameter sets.
    let status = unsafe {
        match job.codec {
            Codec::Avc => CMVideoFormatDescriptionCreateFromH264ParameterSets(None, count, sets, sizes, 4, NonNull::from(&mut out)),
            Codec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(None, count, sets, sizes, 4, None, NonNull::from(&mut out)),
        }
    };
    let format = NonNull::new(out.cast_mut()).filter(|_| status == 0).ok_or_else(|| format!("bad parameter sets for VideoToolbox ({status})"))?;
    // SAFETY: a "Create" function returns the description retained (+1); `CFRetained` takes it over.
    Ok(unsafe { CFRetained::from_raw(format) })
}

/// A ready `CMSampleBuffer` holding a copy of `sample`.
fn sample_buffer(sample: &[u8], pts: i64, format: &CMFormatDescription) -> Result<CFRetained<CMSampleBuffer>, String> {
    let len = sample.len();
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    // SAFETY: CoreMedia allocates (AssureMemoryNow) a block of `len` bytes with the default
    // allocator. No external memory is referenced.
    let status = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            std::ptr::null_mut(),
            len,
            None,
            std::ptr::null(),
            0,
            len,
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        )
    };
    let block = NonNull::new(block).filter(|_| status == 0).ok_or_else(|| format!("cannot allocate a compressed picture ({status})"))?;
    // SAFETY: created retained (+1).
    let block = unsafe { CFRetained::from_raw(block) };
    let source = NonNull::new(sample.as_ptr().cast_mut().cast::<c_void>()).ok_or("empty picture")?;
    // SAFETY: copies `len` bytes from `sample` into the block, which holds exactly `len` bytes.
    let status = unsafe { CMBlockBuffer::replace_data_bytes(source, &block, 0, len) };
    if status != 0 {
        return Err(format!("cannot copy a compressed picture ({status})"));
    }
    let unset = CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 };
    let timing = CMSampleTimingInfo {
        duration: unset,
        presentationTimeStamp: CMTime { value: pts, timescale: 25, flags: CMTimeFlags::Valid, epoch: 0 },
        decodeTimeStamp: unset,
    };
    let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
    // SAFETY: one sample with one timing entry and one size entry, all pointing at locals that
    // outlive the call. The sample buffer retains the block buffer and format description.
    let status = unsafe { CMSampleBuffer::create_ready(None, Some(&block), Some(format), 1, 1, &timing, 1, &len, NonNull::from(&mut out)) };
    let out = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| format!("cannot wrap a compressed picture ({status})"))?;
    // SAFETY: created retained (+1).
    Ok(unsafe { CFRetained::from_raw(out) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_clock_allows_rescaling_but_never_an_adjacent_picture() {
        let stamp = CMTime { value: 48, timescale: 600, flags: CMTimeFlags::Valid, epoch: 0 };
        assert!(matches_ordinal(stamp, 2));
        assert!(!matches_ordinal(stamp, 1));
        assert!(!matches_ordinal(CMTime { flags: CMTimeFlags(0), ..stamp }, 2));
        assert!(!matches_ordinal(CMTime { epoch: 1, ..stamp }, 2));
    }
}
