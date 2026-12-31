//! Optional hardware reads. One private, seek-independent video fragment per
//! batch. A failed batch has no effect on the software decoder or its cache.
mod fallback;
mod native;
mod output;
mod prefetch;
mod process;
mod scrub;
mod seek;
#[cfg(test)]
mod surface;

use std::io::{self, Cursor};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use craft_frame::VideoFrame;
use craft_media::ByteSource;
use craft_media::isobmff::{self, Brand, CodecConfig, FragmentedWriter, Mp4File, SampleEntry, Track, TrackConfig, WriteSample, WriterOptions};
use craft_media_source::{MediaError, Result, cancel::cancelled};

use super::{ISOBMFF_IDENTITY_MATRIX, continuous_edit_mapping, stats, unescape_rbsp};

const INPUT_LIMIT: usize = 16 << 20;
const FRAGMENT_LIMIT: usize = INPUT_LIMIT + (1 << 20);
const OUTPUT_LIMIT: usize = 384 << 20;
const WINDOW_LIMIT: usize = 64 << 20;
const INITIAL_FRAMES: usize = 16;
const MAX_FRAMES: usize = 120;
// The private fragment uses one unit per picture. Original timestamps never
// leave the reader and are restored only after verifying every returned ordinal.
const CLOCK: u32 = 25;

#[derive(Clone, Copy)]
enum Codec {
    Avc,
    Hevc,
}

#[derive(Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    codec: Codec,
    ten: bool,
}

impl Format {
    fn bytes(self) -> usize {
        self.width as usize * self.height as usize * 3 / if self.ten { 1 } else { 2 }
    }

    fn admit(file: &Mp4File, track: &Track) -> Option<Self> {
        let [entry] = track.entries.as_slice() else { return None };
        let v = entry.video.as_ref()?;
        let (width, height) = (u32::from(v.width), u32::from(v.height));
        if file.fragmented
            // ffmpeg writes an edit list even when it presents the whole
            // track from zero. Any other mapping keeps the software route.
            || continuous_edit_mapping(track, file.timescale) != Some((0, 0))
            || !regular(track)
            || track.matrix != ISOBMFF_IDENTITY_MATRIX
            || (track.width, track.height) != (width, height)
            || !(2..=4096).contains(&width)
            || !(2..=2160).contains(&height)
            || (width | height) & 1 != 0
            || v.depth == 32
            || v.pixel_aspect.is_some_and(|par| par != (1, 1))
            || v.clean_aperture.is_some()
            || v.field_info.is_some()
            || v.dolby_vision.is_some()
            || v.mastering_display.is_some()
            || v.content_light.is_some()
            || !matches!(v.color.as_ref(), Some(isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }))
        {
            return None;
        }
        let (codec, ten) = match &entry.codec {
            CodecConfig::Avc(c) if entry.format.0 == *b"avc1" && avc(c, width, height) => (Codec::Avc, false),
            CodecConfig::Hevc(c) if entry.format.0 == *b"hvc1" => (Codec::Hevc, hevc(c, width, height)?),
            _ => return None,
        };
        Some(Self { width, height, codec, ten })
    }
}

fn regular(track: &Track) -> bool {
    let Some(first) = track.samples.first() else { return false };
    let step = i64::from(first.duration);
    track.timescale != 0
        && step > 0
        && first.is_sync
        && track.samples.len() <= 1_000_000
        && track.duration == step as u64 * track.samples.len() as u64
        && track
            .samples
            .iter()
            .enumerate()
            .all(|(i, s)| s.description_index == 1 && s.duration == first.duration && s.pts == s.dts && s.pts == i as i64 * step && s.size != 0)
}

// H.273 code 2 delegates that component to the explicit nclx record.
fn colour(full: bool, codes: [u8; 3]) -> bool {
    !full && codes.into_iter().all(|code| matches!(code, 1 | 2))
}

fn avc(c: &isobmff::AvcConfig, w: u32, h: u32) -> bool {
    use craft_video::h264::decode::params::{Pps, Sps};
    let ([s], [p], 4) = (c.sps.as_slice(), c.pps.as_slice(), c.length_size) else { return false };
    if !(2..=4096).contains(&s.len()) || !(2..=4096).contains(&p.len()) || s[0] & 0x9f != 7 || p[0] & 0x9f != 8 {
        return false;
    }
    let Ok(sps) = Sps::parse(&unescape_rbsp(&s[1..])) else { return false };
    if !matches!(sps.profile_idc, 66 | 77 | 100)
        || (c.profile, c.compatibility, c.level) != (sps.profile_idc, sps.constraint_flags, sps.level_idc)
        || !sps.frame_mbs_only
        || (sps.chroma_format_idc, sps.bit_depth_luma, sps.bit_depth_chroma) != (1, 8, 8)
        || sps.crop_rect() != (0, 0, w, h)
        || sps.width() > w.next_multiple_of(16)
        || sps.height() > h.next_multiple_of(16)
        || sps.vui.as_ref().is_some_and(|v| !colour(v.full_range, [v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients]))
    {
        return false;
    }
    let mut sets = vec![None; 32];
    let Some(slot) = sets.get_mut(sps.id as usize) else { return false };
    *slot = Some(sps);
    Pps::parse(&unescape_rbsp(&p[1..]), &sets).is_ok_and(|pps| pps.num_slice_groups == 1)
}

fn hevc(c: &isobmff::HevcConfig, w: u32, h: u32) -> Option<bool> {
    use craft_video::hevc::decode::params::{Pps, Sps, Vps};
    if c.length_size != 4
        || c.arrays.len() != 3
        || c.arrays.iter().any(|a| {
            let [n] = a.nalus.as_slice() else { return true };
            !(3..=4096).contains(&n.len()) || n[0] != a.nal_type << 1 || n[1] != 1
        })
    {
        return None;
    }
    let (v, s, p) = (c.vps(), c.sps(), c.pps());
    let ([v], [s], [p]) = (v.as_slice(), s.as_slice(), p.as_slice()) else { return None };
    let info = isobmff::HevcSps::parse(s).ok()?;
    let depth = match (info.profile_idc, info.bit_depth_luma, info.bit_depth_chroma) {
        (1, 8, 8) => 8,
        (2, 10, 10) => 10,
        _ => return None,
    };
    let sps = Sps::parse(&unescape_rbsp(&s[2..])).ok()?;
    let vps = Vps::parse(&unescape_rbsp(&v[2..])).ok()?;
    let pps = Pps::parse(&unescape_rbsp(&p[2..])).ok()?;
    if (c.chroma_format_idc, u32::from(c.bit_depth_luma), u32::from(c.bit_depth_chroma)) != (1, depth, depth)
        || c.general_profile_idc != sps.ptl.profile_idc
        || sps.ptl.interlaced_source
        || info.chroma_format_idc != 1
        || vps.id != sps.vps_id
        || pps.sps_id != sps.id
        || sps.crop_rect() != (0, 0, w, h)
        || sps.width > w.next_multiple_of(sps.ctb_size())
        || sps.height > h.next_multiple_of(sps.ctb_size())
        || sps.vui.as_ref().is_some_and(|v| v.field_seq || !colour(v.full_range, [v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients]))
    {
        return None;
    }
    Some(depth == 10)
}

// One VCL NAL per sample. Exclude configuration changes, auxiliary layers,
// leading pictures, open GOPs and additional pictures hidden inside one sample.
// Returns that NAL with its length prefix. Delimiters and prefix SEI may come
// first (x264 opens every file with one). Neither changes decoded samples, so
// drop them instead of showing a device metadata nobody has checked.
fn picture(codec: Codec, mut data: &[u8], sync: bool) -> Option<&[u8]> {
    let mut coded = None;
    for _ in 0..32 {
        if data.is_empty() {
            return coded;
        }
        let (len, tail) = data.split_first_chunk::<4>()?;
        let (nal, rest) = tail.split_at_checked(u32::from_be_bytes(*len) as usize)?;
        let unit = &data[..data.len() - rest.len()];
        data = rest;
        if nal.len() < 3 || nal[0] & 0x80 != 0 || nal.windows(3).any(|b| b == [0, 0, 1]) {
            return None;
        }
        match codec {
            Codec::Avc => match nal[0] & 31 {
                6 | 9 if coded.is_none() => continue,
                5 if sync && nal[0] & 0x60 != 0 => {}
                1 if !sync => {}
                _ => return None,
            },
            Codec::Hevc if nal[0] & 1 == 0 && nal[1] == 1 => match nal[0] >> 1 {
                35 | 39 if coded.is_none() => continue,
                19 | 20 if sync => {}
                0 | 1 if !sync => {}
                _ => return None,
            },
            Codec::Hevc => return None,
        }
        let first = match codec {
            Codec::Avc => nal[1],
            Codec::Hevc => nal[2],
        };
        if coded.is_some() || first & 0x80 == 0 {
            return None;
        }
        coded = Some(unit);
    }
    None
}

#[derive(Clone, Copy)]
enum Transfer {
    Full,
    // Same synchronous GOP and cache policy as Full. Drop decoder
    // references before hwdownload without requesting extra surfaces.
    TrimPreroll,
    // Synchronous VAAPI trims device preroll. Only a proven scan of
    // consecutive IDRs can group independent pictures in one request.
    SingleGopSurface,
    Surface,
    PooledSurface,
    SequentialSurface,
    SequentialGop,
}

impl Transfer {
    // Larger downloads only after the previous window was used in full.
    // Count distinct frame requests so a held frame cannot earn read-ahead.
    fn surface(first: usize, len: usize, used: u64, target: usize) -> Self {
        if len > 1 && target == first + len && used.count_ones() as usize == len { Self::SequentialSurface } else { Self::Surface }
    }
}

#[derive(Clone, Copy)]
struct Batch {
    format: Format,
    start: usize,
    // First frame on the raw and framecrc pipes. Earlier pictures only
    // establish decoder references on backends that can trim on the device.
    download: usize,
    // First retained picture. A reverse request selects the last one.
    target: usize,
    end: usize,
    // Compressed input stays contiguous. Only a synchronous VAAPI reverse
    // run can select nonconsecutive pictures for the two output pipes.
    step: usize,
}

impl Batch {
    fn downloads(self) -> impl ExactSizeIterator<Item = usize> {
        (self.download..self.end).step_by(self.step)
    }

    fn retained(self) -> impl ExactSizeIterator<Item = usize> {
        (self.target..self.end).step_by(self.step)
    }

    fn plan(format: Format, track: &Track, target: usize, room: usize, slots: usize, transfer: Transfer) -> Option<Self> {
        Self::plan_bounded(format, track, target, room, slots, transfer, MAX_FRAMES)
    }

    fn plan_bounded(format: Format, track: &Track, target: usize, room: usize, slots: usize, transfer: Transfer, inputs: usize) -> Option<Self> {
        let start = track.sync_sample_before(target);
        if start > target || !track.samples.get(start)?.is_sync {
            return None;
        }
        let (download, max_keep, max_bytes) = match transfer {
            Transfer::Full => (start, INITIAL_FRAMES, WINDOW_LIMIT),
            Transfer::TrimPreroll | Transfer::SingleGopSurface | Transfer::Surface | Transfer::PooledSurface => (target, INITIAL_FRAMES, WINDOW_LIMIT),
            Transfer::SequentialSurface | Transfer::SequentialGop => (target, u64::BITS as usize, 4 * WINDOW_LIMIT),
        };
        let keep = slots.min(max_keep).min(room.min(max_bytes) / format.bytes());
        let limit = (target + keep).min(start + inputs).min(download + OUTPUT_LIMIT / format.bytes()).min(track.samples.len());
        let single_gop = matches!(transfer, Transfer::Full | Transfer::TrimPreroll | Transfer::SingleGopSurface | Transfer::SequentialGop);
        let mut bytes = 0;
        let mut end = start;
        while end < limit {
            let sample = &track.samples[end];
            if (single_gop && sample.is_sync && end != start) || sample.size as usize > INPUT_LIMIT - bytes {
                break;
            }
            bytes += sample.size as usize;
            end += 1;
        }
        (target < end).then_some(Self { format, start, download, target, end, step: 1 })
    }

    // Keep two independently verified windows within the existing large
    // window bound. A 4K Main10 frame costs twice as much as an NV12 frame.
    fn ahead(format: Format, track: &Track, first: usize, active: usize, room: usize, slots: usize) -> Option<Self> {
        let target = first + active;
        if target >= track.samples.len() {
            return None;
        }
        let free = room.min(4 * WINDOW_LIMIT).checked_sub(active * format.bytes())?;
        Self::plan(format, track, target, free.min(2 * WINDOW_LIMIT), slots.checked_sub(active)?, Transfer::SequentialSurface)
    }

    // Every compressed picture of the run, in order. None on cancellation or
    // a picture that would not decode on its own terms.
    fn samples(self, file: &Mp4File, source: &dyn ByteSource, index: usize, mut each: impl FnMut(&[u8], bool) -> Option<()>) -> Option<()> {
        for i in self.start..self.end {
            if cancelled() {
                return None;
            }
            let data = file.read_sample(source, index, i).ok()?;
            let is_sync = file.tracks[index].samples[i].is_sync;
            each(picture(self.format.codec, &data, is_sync)?, is_sync)?;
        }
        Some(())
    }

    fn fragment(self, file: &Mp4File, source: &dyn ByteSource, index: usize) -> Option<Vec<u8>> {
        let track = &file.tracks[index];
        let (w, h) = (self.format.width as u16, self.format.height as u16);
        let mut entry = match &track.entries.first()?.codec {
            CodecConfig::Avc(c) => SampleEntry::avc(isobmff::AvcConfig::new(c.sps.clone(), c.pps.clone(), 4), w, h),
            CodecConfig::Hevc(c) => SampleEntry::hevc(c.clone(), w, h),
            _ => return None,
        };
        entry.video.as_mut()?.color = Some(isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false });
        let mut writer = FragmentedWriter::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4));
        let id = writer.add_track(TrackConfig::new(entry, CLOCK)).ok()?;
        self.samples(file, source, index, |data, is_sync| {
            writer.write_sample(id, WriteSample { data, duration: 1, composition_offset: 0, is_sync }).ok()?;
            Some(())
        })?;
        let data = writer.finish().ok()?.into_inner();
        (data.len() <= FRAGMENT_LIMIT).then_some(data)
    }
}

#[derive(Default)]
pub(super) struct Route {
    cursor: usize,
    fallback: Option<Arc<fallback::Outcomes>>,
    tried: bool,
    protect_revisits: bool,
    // Lifetime count of opt-in declines, independent of software decode success.
    software_requests: u64,
    unavailable: Option<&'static str>,
    ready: Option<(Format, Arc<process::Install>)>,
    pending: Option<prefetch::Pending>,
    parked: Vec<seek::Window>,
    sync_scan: Option<seek::Scan>,
    scrub: scrub::Scrub,
    forward: bool,
    descending: bool,
    first: usize,
    used: u64,
    frames: Vec<Arc<VideoFrame>>,
}

impl Route {
    pub(super) fn for_cursor(cursor: usize) -> Self {
        Self { cursor, ..Self::default() }
    }

    // Snapshot the declining cursor before software can swap it out. The
    // same track and ordinal can be in flight on multiple export workers.
    pub(super) fn recovery(&self) -> Option<fallback::Recovery> {
        Some(fallback::Recovery { outcomes: self.fallback.clone()?, cursor: self.cursor, route_total: self.software_requests })
    }

    fn decode_failure(&mut self, prefetched: bool, error: &io::Error) -> &'static str {
        if prefetched && error.kind() == io::ErrorKind::Interrupted {
            return "prefetch_interrupted";
        }
        log::warn!("media: hardware decode failed ({error}), using software for this source");
        self.ready = None;
        self.unavailable = Some("disabled_after_error");
        self.clear();
        if prefetched { "prefetch_failed" } else { "decode_failed" }
    }

    pub(super) fn clear(&mut self) {
        self.sync_scan = None;
        self.scrub = scrub::Scrub::default();
        self.parked.clear();
        self.clear_active();
    }

    fn clear_active(&mut self) {
        if !self.frames.is_empty() {
            log::debug!("media: hardware window served {} distinct pictures of {}", self.used.count_ones(), self.frames.len());
        }
        stats::evicted(self.frames.len() as u64);
        self.pending = None;
        self.frames.clear();
        self.descending = false;
        self.used = 0;
    }

    // Start once after three quarters of the window have been requested.
    // Holds are harmless. A turn or skipped index disarms this run.
    fn record_hit(&mut self, i: usize) -> bool {
        let seen = self.used.count_ones() as usize;
        if self.descending {
            // In a reverse run the used bits form a contiguous suffix.
            let last = self.frames.len() - seen;
            if i == last || i + 1 == last {
                self.used |= 1u64 << i;
                return false;
            }
            self.descending = false;
            self.pending = None;
        }
        if i == seen && self.forward {
            self.used |= 1u64 << i;
            return i + 1 == (self.frames.len() * 3).div_ceil(4);
        }
        if i + 1 != seen {
            self.forward = false;
            self.pending = None;
        }
        self.used |= 1u64 << i;
        false
    }

    pub(super) fn frame(
        &mut self,
        file: &Mp4File,
        source: &dyn ByteSource,
        index: usize,
        target: usize,
        room: usize,
        slots: usize,
    ) -> Result<Option<Arc<VideoFrame>>> {
        let track = &file.tracks[index];
        if !self.tried {
            self.tried = true;
            if std::env::var_os("EFFECTCRAFT_HW_DECODE").is_some() {
                self.unavailable = Some("admission");
                self.ready = Format::admit(file, track).and_then(|f| match process::Install::load() {
                    Ok(install) => {
                        self.protect_revisits = install.prefetch() && std::env::var("EFFECTCRAFT_HW_KEEP_REVISITS").as_deref() == Ok("1");
                        self.unavailable = None;
                        Some((f, Arc::new(install)))
                    }
                    Err(error) => {
                        self.unavailable = Some("install");
                        log::warn!("media: hardware decode unavailable ({error}), using software");
                        None
                    }
                });
                self.fallback = Some(Arc::default());
            }
        }
        let fallback = |route: &mut Self, reason: &'static str| {
            route.software_requests = route.software_requests.saturating_add(1);
            log::debug!(
                "media: hw_decode route=software_requested track={index} ordinal={target} reason={reason} room_bytes={room} slots={slots} route_total={} cursor={}",
                route.software_requests,
                route.cursor
            );
            Ok(None)
        };
        let Some((format, install)) = self.ready.clone() else {
            return self.unavailable.map_or(Ok(None), |reason| fallback(self, reason));
        };
        if cancelled() {
            self.clear();
            return Err(MediaError::Cancelled);
        }
        self.trim_hold(format, room, slots);
        if let Some((hit, predict)) = self.lookup(target, install.pool) {
            stats::hit();
            if predict
                && install.prefetch()
                && let Some(batch) = self.prediction(format, track, room, slots)
                && let Ok(permit) = process::Permit::acquire(batch)
                && let Some(input) = install.input(batch, file, source, index)
            {
                self.parked.clear();
                self.pending = prefetch::Pending::start(batch, self.descending, move |stop| install.decode(batch, input, permit, stop)).ok();
            }
            if cancelled() {
                self.clear();
                return Err(MediaError::Cancelled);
            }
            return Ok(Some(hit));
        }
        let pending = self.pending.take().filter(|job| job.matches(target, room, slots));
        let transfer = if cfg!(target_os = "macos") {
            self.mac_transfer(target, install.pool)
        } else if install.pool {
            Transfer::PooledSurface
        } else if install.api == "vaapi" {
            Transfer::SingleGopSurface
        } else if install.trim_preroll {
            Transfer::TrimPreroll
        } else {
            Transfer::Full
        };
        let started = stats::timer();
        let (batch, result, prefetched) = if let Some(job) = pending {
            let (batch, reverse) = (job.batch, job.reverse);
            let result = job.finish();
            // An interrupted prediction must leave the active window usable.
            // Cancellation and terminal errors clear it below.
            if result.is_ok() {
                self.clear();
                self.descending = reverse;
            }
            (batch, result, true)
        } else {
            let transfer = if install.sequential_gop { self.forward_transfer(track, target, transfer) } else { transfer };
            let batch = self.demand(format, track, target, room, slots, transfer);
            let Some(batch) = batch.or_else(|| if install.native { self.native_long_seek(format, track, target, room, slots) } else { None }) else {
                return fallback(self, "no_batch");
            };
            let permit = match process::Permit::acquire(batch) {
                Ok(permit) => permit,
                Err(reason) => return fallback(self, reason),
            };
            let Some(input) = install.input(batch, file, source, index) else {
                if cancelled() {
                    self.clear();
                    return Err(MediaError::Cancelled);
                }
                return fallback(self, "input_unavailable");
            };
            (batch, install.decode(batch, input, permit, &AtomicBool::new(false)), false)
        };
        stats::add_decode_time(started);
        if cancelled() {
            self.clear();
            return Err(MediaError::Cancelled);
        }
        match result {
            Ok(pictures) => {
                stats::miss();
                let hit = self.publish(batch, track, target, pictures);
                if hit.is_none() {
                    return fallback(self, "publish_miss");
                }
                // A forward prediction entered one picture late has a hole
                // in its used prefix. A hold must not earn more speculation.
                if prefetched && target != batch.target {
                    self.forward = false;
                }
                log::debug!(
                    "media: hw_decode route=batch_published track={index} ordinal={target} requested_api={} pool={} input_frames={} surface_preroll={} pipe_bytes={} cached_frames={} prefetched={prefetched} demand_us={}",
                    install.api,
                    install.pool,
                    batch.end - batch.start,
                    batch.download - batch.start,
                    batch.downloads().len() * batch.format.bytes(),
                    self.frames.len(),
                    started.elapsed().as_micros()
                );
                Ok(hit)
            }
            // An earlier request may have been cancelled while this one
            // still wants its successor. Leave the route available.
            Err(error) => {
                let reason = self.decode_failure(prefetched, &error);
                fallback(self, reason)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Batch, Codec, Format, Track, Transfer, WINDOW_LIMIT, colour, isobmff, picture, regular};
    use crate::craft_source::tests::generated_h264_movie;

    #[test]
    fn backward_and_end_seeks_plan_independent_sync_runs() {
        let movie = generated_h264_movie(11, 4, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        assert!(regular(track));
        let format = Format { width: track.width, height: track.height, codec: Codec::Avc, ten: false };
        for target in [10, 5, 0, 7, 2, 9] {
            let run = Batch::plan(format, track, target, WINDOW_LIMIT, 16, Transfer::Full).unwrap();
            assert_eq!(run.start, track.sync_sample_before(target));
            assert!(run.start <= target && target < run.end);
            assert!(track.samples[run.start].is_sync);
            assert!(track.samples[run.start + 1..run.end].iter().all(|s| !s.is_sync));
            assert!(run.end == track.samples.len() || track.samples[run.end].is_sync);
            assert!(Batch::plan(format, track, target, format.bytes() - 1, 16, Transfer::Full).is_none());
            assert!(Batch::plan(format, track, target, WINDOW_LIMIT, 0, Transfer::Full).is_none());
            let one = Batch::plan(format, track, target, format.bytes(), 16, Transfer::Full).unwrap();
            assert_eq!(one.end, target + 1);
        }
        let reordered = generated_h264_movie(12, 12, 2);
        let file = isobmff::open(reordered.bytes.as_ref()).unwrap();
        assert!(!regular(&file.tracks[0]));
    }

    #[test]
    fn trimming_without_prefetch_preserves_the_reference_run_and_cache_window() {
        let movie = generated_h264_movie(64, 60, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let next = track.samples.iter().enumerate().skip(1).find(|(_, s)| s.is_sync).unwrap().0;
        for ten in [false, true] {
            let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten };
            let plan = |target, transfer| Batch::plan(format, track, target, WINDOW_LIMIT, 16, transfer);
            let full = plan(3, Transfer::Full).unwrap();
            let trimmed = plan(3, Transfer::TrimPreroll).unwrap();
            assert_eq!(trimmed.start..trimmed.end, full.start..full.end);
            assert!(trimmed.downloads().eq(full.retained()));
            assert!(trimmed.downloads().len() < full.downloads().len());
            assert!(plan(next - 1, Transfer::Full).is_none());
            let tail = plan(next - 1, Transfer::TrimPreroll).unwrap();
            assert_eq!(tail.start, track.sync_sample_before(next - 1));
            assert!(tail.downloads().eq(next - 1..next));
        }
    }

    #[test]
    fn synchronous_surface_seek_charges_only_the_suffix_and_stops_at_the_next_idr() {
        let movie = generated_h264_movie(64, 60, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let next = track.samples.iter().enumerate().skip(1).find(|(_, sample)| sample.is_sync).unwrap().0;
        let target = next - 2;
        for ten in [false, true] {
            let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten };
            let bytes = format.bytes();
            let plan = |room, slots| Batch::plan(format, track, target, room, slots, Transfer::SingleGopSurface);
            assert!(Batch::plan(format, track, target, WINDOW_LIMIT, 16, Transfer::Full).is_none());
            let run = plan(WINDOW_LIMIT, 16).unwrap();
            assert_eq!(run.start, track.sync_sample_before(target));
            assert!(run.start < run.download);
            assert_eq!(run.download, target);
            assert_eq!(run.end, next);
            assert!(plan(bytes - 1, 16).is_none());
            assert!(plan(WINDOW_LIMIT, 0).is_none());
            let one = plan(WINDOW_LIMIT, 1).unwrap();
            assert_eq!(one.end - one.download, 1);
            assert!(one.end - one.start > super::OUTPUT_LIMIT / bytes);
        }
    }

    #[test]
    fn surface_window_keeps_sync_points_but_only_downloads_requested_suffix() {
        let movie = generated_h264_movie(11, 4, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: track.width, height: track.height, codec: Codec::Avc, ten: false };
        let target = 3;
        let run = Batch::plan(format, track, target, format.bytes() * 3, 16, Transfer::Surface).unwrap();
        assert!(run.start < run.download);
        assert_eq!(run.download, target);
        assert_eq!(run.end - run.download, 3);
        assert!(track.samples[run.download + 1..run.end].iter().any(|s| s.is_sync));
        let deep = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten: true };
        let movie = generated_h264_movie(60, 60, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        // Two different requests at the start of a contiguous run earn a
        // larger window. A hold, jump, or tight cache still limits it.
        let planned = |used, target, room| {
            let transfer = Transfer::surface(0, 2, used, target);
            let batch = Batch::plan(deep, track, target, room, 64, transfer).unwrap();
            batch.end - batch.download
        };
        let sequential = planned(0b11, 2, super::OUTPUT_LIMIT);
        assert!(sequential > planned(0b01, 2, super::OUTPUT_LIMIT));
        assert!(sequential > planned(0b11, 9, super::OUTPUT_LIMIT));
        assert_eq!(planned(0b11, 2, deep.bytes()), 1);

        let tail = Batch::plan(deep, track, 59, WINDOW_LIMIT, 16, Transfer::Surface).unwrap();
        assert!((tail.end - tail.start) * deep.bytes() > super::OUTPUT_LIMIT);
        assert_eq!(tail.end - tail.download, 1);
    }

    #[test]
    fn ahead_charges_both_windows_and_never_transfers_preroll() {
        let movie = generated_h264_movie(16, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        for ten in [false, true] {
            let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten };
            let bytes = format.bytes();
            let ahead = |room, slots| Batch::ahead(format, track, 2, 3, room, slots);
            assert!(ahead(4 * bytes - 1, 8).is_none());
            assert!(ahead(8 * bytes, 3).is_none());
            let batch = ahead(5 * bytes, 8).unwrap();
            assert_eq!(batch.download, batch.target);
            assert_eq!(batch.target, 5);
            assert!(batch.start < batch.target);
            assert_eq!(batch.end, 7);
            let baseline = Batch::plan(format, track, batch.target, 2 * bytes, 8, Transfer::Full).unwrap();
            assert!(batch.end - batch.download < baseline.end - baseline.download);
            assert!(Batch::ahead(format, track, 13, 3, WINDOW_LIMIT, 16).is_none());
        }
    }

    #[test]
    fn a_sync_flag_cannot_promote_a_predicted_picture_or_an_open_gop() {
        // Synthetic length-prefixed NAL prefixes, not decodable pictures.
        let avc = [0, 0, 0, 3, 0x41, 0x80, 0x7f];
        let hevc = [0, 0, 0, 3, 21 << 1, 1, 0x80];
        assert_eq!(picture(Codec::Avc, &avc, false), Some(&avc[..]));
        assert!(picture(Codec::Avc, &avc, true).is_none());
        assert!(picture(Codec::Hevc, &hevc, true).is_none());
        assert!(picture(Codec::Avc, &[avc, avc].concat(), false).is_none());
        assert!(picture(Codec::Avc, &avc[..6], false).is_none());
        assert!(colour(false, [1, 2, 1]));
        assert!(!colour(true, [1, 1, 1]));
        assert!(!colour(false, [1, 16, 1]));
    }

    #[test]
    fn only_an_edit_that_presents_the_track_from_zero_is_admitted() {
        let movie = generated_h264_movie(4, 4, 0);
        let mut file = isobmff::open(movie.bytes.as_ref()).unwrap();
        file.tracks[0].entries[0].video.as_mut().unwrap().color = Some(isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false });
        let track = file.tracks[0].clone();
        assert!(Format::admit(&file, &track).is_some());
        let whole = isobmff::Edit { segment_duration: 100, media_time: 0, media_rate: 0x0001_0000 };
        let admitted = |edits: &[isobmff::Edit], edit_offset| {
            let mut track = track.clone();
            track.edits = edits.to_vec();
            track.edit_offset = edit_offset;
            Format::admit(&file, &track).is_some()
        };
        assert!(admitted(&[whole], 0));
        let late = isobmff::Edit { media_time: 1, ..whole };
        let empty = isobmff::Edit { media_time: -1, ..whole };
        let dwell = isobmff::Edit { media_rate: 0, ..whole };
        for (edits, offset) in [(&[late][..], -1), (&[empty, whole], 1), (&[dwell], 0), (&[whole, whole], 0), (&[whole], 1)] {
            assert!(!admitted(edits, offset));
        }
    }

    #[test]
    fn only_metadata_ahead_of_the_picture_is_dropped() {
        // Synthetic length-prefixed NAL prefixes, not decodable pictures.
        let cases: [(Codec, &[u8], &[u8], &[u8]); 2] = [
            (Codec::Avc, &[0, 0, 0, 3, 9, 0x10, 0x80], &[0, 0, 0, 4, 6, 5, 0, 0x80], &[0, 0, 0, 3, 0x65, 0x80, 0x7f]),
            (Codec::Hevc, &[0, 0, 0, 3, 35 << 1, 1, 0x50], &[0, 0, 0, 4, 39 << 1, 1, 5, 0x80], &[0, 0, 0, 3, 19 << 1, 1, 0x80]),
        ];
        for (codec, delimiter, sei, coded) in cases {
            let unit = [delimiter, sei, sei, coded].concat();
            assert_eq!(picture(codec, &unit, true), Some(coded));
            // Metadata cannot stand in for a picture, trail one, hide a
            // second one or excuse a wrong sync flag or a cut length.
            assert!(picture(codec, sei, true).is_none());
            assert!(picture(codec, &[coded, sei].concat(), true).is_none());
            assert!(picture(codec, &[sei, coded, coded].concat(), true).is_none());
            assert!(picture(codec, &unit, false).is_none());
            assert!(picture(codec, &unit[..unit.len() - 1], true).is_none());
        }
    }
}
