//! WebM output (VP9 video, optional VP9 alpha, Opus audio) and audio-only WAV / AIFF.
//!
//! The WebM container is written from the Matroska / WebM specifications (IETF RFC 8794 EBML,
//! the Matroska element registry and the WebM container guidelines): EBML header, Segment
//! (size patched at the end), Info, Tracks and one or more Clusters per group of frames. Video frames are
//! SimpleBlocks; with alpha (Channels: RGB + Alpha) each frame is a BlockGroup whose
//! BlockAdditional (BlockAddID 1) carries a second VP9 frame coding the alpha channel as luma,
//! with `AlphaMode` 1 on the track, as WebM defines. VP9 comes from `craft_video::vp9` (key
//! frames every two seconds, inter frames between them: SimpleBlocks carry the key flag, inter
//! BlockGroups a ReferenceBlock; the alpha stream's key frames line up with the colour stream's),
//! Opus from `craft_audio::opus::Encoder` (SILK / hybrid / CELT, 48 kHz, 20 ms packets,
//! `CodecDelay` = pre-skip, final packet trimmed with `DiscardPadding`). WAV (RIFF, PCM or IEEE float; RF64 past 4 GiB) and AIFF (big-endian
//! PCM, 80-bit extended sample rate; AIFF-C `fl32` for float; an error past 4 GiB, which AIFF
//! cannot hold) follow their published file layouts.

use std::io::{Seek, SeekFrom, Write};

use craft_audio::opus::encoder as opus;
use craft_audio::pcm_export;
use effectcraft_project::Comp;
use effectcraft_project::render_queue::{AudioFormat, Channels, OPUS_RATE};
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, rgba_to_yuv420_mean};
use effectcraft_time::{FrameRate, Tick};

use crate::encode::{Codes, Input, Pixels, mix_channels, mono, output_codes, pcm_bytes, planes_mismatch, priors};
use crate::kept::{Runs, Stream, StreamPlan};
use crate::pipeline::{Beside, Stage};
use crate::{Cx, ExportError, OutputModule, Report, Result, State, io, wants_audio_for};

pub(crate) mod cluster;
#[cfg(not(target_arch = "wasm32"))]
mod loudness;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod pcm;
mod vp9;
use cluster::{Packet, write_clusters};

struct Vp9Pair {
    color: vp9::Lane,
    alpha: Option<vp9::Lane>,
    #[cfg(not(target_arch = "wasm32"))]
    shared: Option<vp9::shared::Shared>,
    #[cfg(not(target_arch = "wasm32"))]
    _permit: Option<crate::credits::Permit>,
}

impl Drop for Vp9Pair {
    fn drop(&mut self) {
        self.color.report("colour");
        if let Some(alpha) = &self.alpha {
            alpha.report("alpha");
        }
    }
}

impl Vp9Pair {
    fn new(tracks: &vp9::Tracks, reuse: bool, _shared: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let bytes = tracks.scratch(reuse);
        #[cfg(not(target_arch = "wasm32"))]
        let permit = if bytes == 0 { None } else { crate::credits::try_acquire(crate::credits::Stage::Encode, bytes) };
        #[cfg(not(target_arch = "wasm32"))]
        let admitted = permit.is_some();
        #[cfg(target_arch = "wasm32")]
        let admitted = false;
        let make = |cfg| vp9::Lane::new(cfg, admitted && reuse, admitted && tracks.screen);
        Self {
            color: make(&tracks.color),
            alpha: tracks.alpha.as_ref().map(make),
            #[cfg(not(target_arch = "wasm32"))]
            shared: if _shared && !reuse { vp9::shared::Shared::new(tracks) } else { None },
            #[cfg(not(target_arch = "wasm32"))]
            _permit: permit,
        }
    }
}

// Element ids (with their length markers).
pub(crate) const EBML: u32 = 0x1A45_DFA3;
pub(crate) const SEGMENT: u32 = 0x1853_8067;
pub(crate) const INFO: u32 = 0x1549_A966;
pub(crate) const TRACKS: u32 = 0x1654_AE6B;
pub(crate) const TRACK_ENTRY: u32 = 0xAE;
pub(crate) const CLUSTER: u32 = 0x1F43_B675;

pub(crate) fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().position(|x| *x != 0).unwrap_or(3);
    b[skip..].to_vec()
}

/// EBML variable-size integer for an element data size (shortest form).
pub(crate) fn vint(n: u64) -> Vec<u8> {
    for len in 1..=8u32 {
        let max = (1u64 << (7 * len)) - 2;
        if n <= max {
            let marked = n | (1u64 << (7 * len));
            return marked.to_be_bytes()[8 - len as usize..].to_vec();
        }
    }
    let mut v = vec![0x01];
    v.extend_from_slice(&n.to_be_bytes()[1..]);
    v
}

pub(crate) fn el(out: &mut Vec<u8>, id: u32, data: &[u8]) {
    out.extend(id_bytes(id));
    out.extend(vint(data.len() as u64));
    out.extend_from_slice(data);
}

pub(crate) fn el_uint(out: &mut Vec<u8>, id: u32, v: u64) {
    let b = v.to_be_bytes();
    let skip = b.iter().position(|x| *x != 0).unwrap_or(7);
    el(out, id, &b[skip..]);
}

pub(crate) fn el_float(out: &mut Vec<u8>, id: u32, v: f64) {
    el(out, id, &v.to_be_bytes());
}

/// Video ▸ `Colour` (RFC 9559): the frames' matrix, range, transfer and primaries as H.273 code
/// points, with Range 1 (broadcast), the limited range every encoder here writes (#2925). VP9's
/// own `color_space` only carries the matrix and range, so without this a Rec. 2020, P3, PQ or
/// HLG render reads as BT.709. Each writer passes its own codes, since the VP9 and AV1 paths
/// convert to Y'CbCr separately; both convert with BT.709 today, so both say matrix 1. Renders have
/// no mastering display or content light levels, so there is no `MasteringMetadata`, `MaxCLL` or
/// `MaxFALL` to write.
fn colour(video: &mut Vec<u8>, c: Codes) {
    let mut colour = vec![];
    el_uint(&mut colour, 0x55B1, c.matrix.into()); // MatrixCoefficients
    el_uint(&mut colour, 0x55B9, 1); // Range: broadcast
    el_uint(&mut colour, 0x55BA, c.transfer.into()); // TransferCharacteristics
    el_uint(&mut colour, 0x55BB, c.primaries.into()); // Primaries
    el(video, 0x55B0, &colour);
}

pub(crate) fn el_str(out: &mut Vec<u8>, id: u32, s: &str) {
    el(out, id, s.as_bytes());
}

#[derive(Clone)]
struct Frame {
    ms: i64,
    track: u64,
    /// A key frame (VP9) or any audio packet.
    key: bool,
    /// Timestamp of the previous video frame (ReferenceBlock of inter frames).
    prev_ms: Option<i64>,
    data: Vec<u8>,
    alpha: Option<Vec<u8>>,
    discard_ns: u32,
}

impl Frame {
    fn packet(&self) -> Packet<'_> {
        Packet {
            ms: self.ms,
            track: self.track,
            key: self.key,
            prev_ms: self.prev_ms,
            data: &self.data,
            alpha: self.alpha.as_deref(),
            discard_ns: self.discard_ns,
        }
    }
}

/// The Opus encoder of a WebM output: the module's channel count, bitrate and application.
fn opus_encoder(output: &OutputModule) -> Result<opus::Encoder> {
    let channels = output.audio_channels;
    let kbps = output.opus_bitrate_kbps;
    if !(1..=2).contains(&channels) {
        return Err(ExportError::Unsupported(format!("Opus requires mono or stereo, got {channels} channels")));
    }
    // The encoder otherwise silently raises a stereo target below 12 kbps.
    let min = 6 * u32::from(channels);
    if !(min..=510).contains(&kbps) {
        return Err(ExportError::Unsupported(format!("Opus at {channels} channels requires {min}–510 kbps, got {kbps} kbps")));
    }
    let app = match output.opus_application {
        effectcraft_project::render_queue::OpusApplication::Audio => opus::Application::Audio,
        effectcraft_project::render_queue::OpusApplication::Voip => opus::Application::Voip,
    };
    opus::Encoder::with_application(channels, kbps * 1000, app).map_err(opus_error)
}

/// An Opus encoder error as an export error.
pub(crate) fn opus_error(e: opus::Error) -> ExportError {
    ExportError::Encode(format!("Opus: {e}"))
}

/// Milliseconds from the start to frame `k` at `rate`, rounded to nearest.
pub(crate) fn frame_ms(rate: FrameRate, k: u64) -> i64 {
    ((k as i128 * 1000 * rate.den as i128 + rate.num as i128 / 2) / rate.num as i128) as i64
}

/// The video TrackEntry body (track 1): codec id, optional CodecPrivate, default duration and
/// size; `alpha` adds the alpha-mode flags; `codes` describes the frames as the writer converted
/// them ([`colour`]).
pub(crate) fn video_track(codec: &str, private: Option<&[u8]>, rate: FrameRate, w: u32, h: u32, alpha: bool, codes: Codes) -> Vec<u8> {
    let mut v = vec![];
    el_uint(&mut v, 0xD7, 1);
    el_uint(&mut v, 0x73C5, 1);
    el_uint(&mut v, 0x83, 1);
    el_uint(&mut v, 0x9C, 0);
    el_str(&mut v, 0x86, codec);
    if let Some(p) = private {
        el(&mut v, 0x63A2, p);
    }
    el_uint(&mut v, 0x23E383, (1_000_000_000u128 * rate.den as u128 / rate.num.max(1) as u128) as u64);
    if alpha {
        el_uint(&mut v, 0x55EE, 1);
    }
    let mut video = vec![];
    el_uint(&mut video, 0xB0, w as u64);
    el_uint(&mut video, 0xBA, h as u64);
    if alpha {
        el_uint(&mut video, 0x53C0, 1);
    }
    colour(&mut video, codes);
    el(&mut v, 0xE0, &video);
    v
}

pub(crate) fn webm_head(duration_ms: f64, video: &[u8], audio: &OpusTrack) -> (Vec<u8>, u64, u64) {
    let mut head = vec![];
    let mut eb = vec![];
    el_uint(&mut eb, 0x4286, 1);
    el_uint(&mut eb, 0x42F7, 1);
    el_uint(&mut eb, 0x42F2, 4);
    el_uint(&mut eb, 0x42F3, 8);
    el_str(&mut eb, 0x4282, "webm");
    el_uint(&mut eb, 0x4287, 4);
    el_uint(&mut eb, 0x4285, 2);
    el(&mut head, EBML, &eb);
    // Segment with an 8-byte size patched at the end.
    head.extend(id_bytes(SEGMENT));
    let size_pos = head.len() as u64;
    head.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seg_start = head.len() as u64;
    let mut info = vec![];
    el_uint(&mut info, 0x2AD7B1, 1_000_000);
    el_float(&mut info, 0x4489, duration_ms);
    el_str(&mut info, 0x4D80, "EffectCraft");
    el_str(&mut info, 0x5741, "EffectCraft");
    el(&mut head, INFO, &info);
    let mut tracks = vec![];
    el(&mut tracks, TRACK_ENTRY, video);
    if let Some(o) = &audio.enc {
        let mut a = vec![];
        el_uint(&mut a, 0xD7, 2);
        el_uint(&mut a, 0x73C5, 2);
        el_uint(&mut a, 0x83, 2);
        el_uint(&mut a, 0x9C, 0);
        el_str(&mut a, 0x86, "A_OPUS");
        el(&mut a, 0x63A2, &o.opus_head());
        el_uint(&mut a, 0x56AA, u64::from(opus_ns(usize::from(o.pre_skip()))));
        el_uint(&mut a, 0x56BB, 80_000_000);
        el_uint(&mut a, 0x23E383, u64::from(opus_ns(opus::Encoder::FRAME_SIZE)));
        let mut au = vec![];
        el_float(&mut au, 0xB5, OPUS_RATE as f64);
        el_uint(&mut au, 0x9F, u64::from(o.channels()));
        el(&mut a, 0xE1, &au);
        el(&mut tracks, TRACK_ENTRY, &a);
    }
    el(&mut head, TRACKS, &tracks);
    (head, size_pos, seg_start)
}

pub(crate) fn finish_segment(job: &Cx, file: crate::out::Out<'_>, size_pos: u64, seg_len: u64) -> Result<u64> {
    job.timed(Stage::Write, || patch_segment(file, size_pos, seg_len))
}

/// Companion muxes run inside the leader's sample write timer.
pub(crate) fn patch_segment(mut file: crate::out::Out<'_>, size_pos: u64, seg_len: u64) -> Result<u64> {
    let size = cluster::segment_size(seg_len)?;
    file.seek(SeekFrom::Start(size_pos)).map_err(io)?;
    file.write_all(&size).map_err(io)?;
    file.seek(SeekFrom::End(0)).map_err(io)?;
    file.finish()
}

/// Round once to the closest nanosecond. Both the codec delay and the discard
/// are shorter than a packet, so a positive signed four-byte EBML value fits.
fn opus_ns(samples: usize) -> u32 {
    let rate = u64::from(OPUS_RATE);
    ((samples as u64 * 1_000_000_000 + rate / 2) / rate) as u32
}

/// Shared by a single ladder admission group. Capture only the first
/// four-second-or-shorter chunk. At very low video rates later chunks
/// still take the ordinary bounded path, with the original mix boundaries.
#[derive(Default)]
pub(crate) struct OpusMix {
    first: Option<(Tick, Vec<f32>)>,
}

impl OpusMix {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fits_parallel_group(&self) -> bool {
        self.first.as_ref().is_some_and(|(_, samples)| !samples.is_empty() && samples.len() <= 2 * OPUS_RATE as usize)
    }

    fn append(&mut self, job: &Cx, start: Tick, frames: usize, channels: u8, dst: &mut Vec<f32>) {
        let (at, stereo) = self.first.get_or_insert_with(|| (start, crate::encode::mix_channels(job, start, frames, OPUS_RATE, 2)));
        if *at != start || stereo.len() != frames * 2 {
            dst.extend(crate::encode::mix_channels(job, start, frames, OPUS_RATE, channels));
        } else {
            Self::append_stereo(stereo, channels, dst);
        }
    }

    fn append_stereo(stereo: &[f32], channels: u8, dst: &mut Vec<f32>) {
        if channels == 1 {
            dst.extend(crate::encode::mono(stereo));
        } else {
            dst.extend_from_slice(stereo);
        }
    }
}

pub(crate) struct OpusTrack {
    enc: Option<opus::Encoder>,
    cursor: i64,
    end: i64,
    pcm: Vec<f32>,
    packets: u64,
}

impl OpusTrack {
    pub(crate) fn new(job: &Cx, start: Tick, end: Tick) -> Result<Self> {
        Self::for_output(job, job.output, start, end)
    }

    pub(crate) fn for_output(job: &Cx, output: &OutputModule, start: Tick, end: Tick) -> Result<Self> {
        // A saved PCM preference is inactive for Opus. Its mixer, OpusHead and
        // SamplingFrequency all use the codec's 48 kHz clock.
        let cursor = start.to_units_floor(i64::from(OPUS_RATE));
        let end = end.to_units_floor(i64::from(OPUS_RATE));
        let enc = (end > cursor && wants_audio_for(job, output)).then(|| opus_encoder(output)).transpose()?;
        Ok(Self { enc, cursor, end, pcm: vec![], packets: 0 })
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enc.is_some()
    }

    /// Called before mixing. Duration is a float in Segment ticks, so preserve
    /// fractional milliseconds and include a longer off-grid audio selection.
    pub(crate) fn duration_ms(&self, rate: FrameRate, total: u64) -> f64 {
        let video = total as f64 * 1000.0 * rate.den as f64 / rate.num as f64;
        let audio = if self.enabled() { (self.end - self.cursor) as f64 * 1000.0 / f64::from(OPUS_RATE) } else { 0.0 };
        video.max(audio)
    }

    pub(crate) fn until(&mut self, job: &Cx, until: Tick, finish: bool, push: impl FnMut(i64, Vec<u8>, u32)) -> Result<()> {
        self.until_mixed(job, until, finish, None, push)
    }

    fn boundary(&self, until: Tick, finish: bool) -> i64 {
        if finish { self.end } else { until.to_units_floor(i64::from(OPUS_RATE)).min(self.end) }
    }

    /// A silent leader supplies no PCM. Mix the first audible follower's
    /// interval once, before workers borrow it, without advancing any track.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn seed_mix(&self, job: &Cx, until: Tick, finish: bool, mix: &mut OpusMix) {
        if mix.first.is_some() || !self.enabled() {
            return;
        }
        let Some(n) = self.boundary(until, finish).checked_sub(self.cursor) else { return };
        if (1..=i64::from(OPUS_RATE)).contains(&n) {
            let start = Tick::from_units(self.cursor, i64::from(OPUS_RATE));
            mix.first = Some((start, crate::encode::mix_channels(job, start, n as usize, OPUS_RATE, 2)));
        }
    }

    /// Workers only see immutable, complete PCM. Decline before touching
    /// history on a different interval, a slow frame or an empty last mix.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn encode_shared(&mut self, mix: &OpusMix, until: Tick, finish: bool, mut push: impl FnMut(i64, Vec<u8>, u32)) -> Option<Result<()>> {
        let (start, stereo) = mix.first.as_ref()?;
        let channels = self.enc.as_ref()?.channels();
        let end = self.boundary(until, finish);
        let frames = end.checked_sub(self.cursor)?;
        if !mix.fits_parallel_group() || stereo.len() as i64 != frames.checked_mul(2)? || *start != Tick::from_units(self.cursor, i64::from(OPUS_RATE)) {
            return None;
        }
        OpusMix::append_stereo(stereo, channels, &mut self.pcm);
        self.cursor = end;
        Some(self.encode_ready(finish, &mut push))
    }

    pub(crate) fn until_mixed(
        &mut self,
        job: &Cx,
        until: Tick,
        finish: bool,
        mut shared: Option<&mut OpusMix>,
        mut push: impl FnMut(i64, Vec<u8>, u32),
    ) -> Result<()> {
        let Some(channels) = self.enc.as_ref().map(|enc| enc.channels()) else { return Ok(()) };
        let end = self.boundary(until, finish);
        loop {
            if job.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(ExportError::Cancelled);
            }
            // Even one very slow video frame can span hundreds of seconds.
            if end > self.cursor {
                let n = (end - self.cursor).min(4 * i64::from(OPUS_RATE));
                let start = Tick::from_units(self.cursor, i64::from(OPUS_RATE));
                if let Some(mix) = shared.take() {
                    mix.append(job, start, n as usize, channels, &mut self.pcm);
                } else {
                    self.pcm.extend(crate::encode::mix_channels(job, start, n as usize, OPUS_RATE, channels));
                }
                self.cursor += n;
            }
            let done = self.cursor >= end;
            self.encode_ready(finish && done, &mut push)?;
            if done {
                return Ok(());
            }
        }
    }

    fn encode_ready(&mut self, finish: bool, push: &mut impl FnMut(i64, Vec<u8>, u32)) -> Result<()> {
        let Some(enc) = self.enc.as_mut() else { return Ok(()) };
        let channels = usize::from(enc.channels());
        let frame = opus::Encoder::FRAME_SIZE;
        let fs = frame * channels;
        let mut discard_ns = 0;
        if finish && (self.packets != 0 || !self.pcm.is_empty()) {
            // The overlap still has to drain even when an earlier cluster consumed
            // all PCM. Only the zeros beyond the delay belong in DiscardPadding.
            let needed = self.pcm.len() / channels + usize::from(enc.pre_skip());
            let coded = needed.div_ceil(frame) * frame;
            discard_ns = opus_ns(coded - needed);
            self.pcm.resize(coded * channels, 0.0);
        }
        let count = self.pcm.len() / fs;
        for (i, packet) in self.pcm.chunks_exact(fs).enumerate() {
            let ms = (self.packets * frame as u64 * 1000 / u64::from(OPUS_RATE)) as i64;
            let trim = if i + 1 == count { discard_ns } else { 0 };
            push(ms, enc.encode_float(packet).map_err(opus_error)?, trim);
            self.packets += 1;
        }
        self.pcm.drain(..count * fs);
        Ok(())
    }
}

/// VP9 mean chroma is local to each two-row group. Compare all four
/// channels of every pair before reusing the first pair's conversion.
fn repeated_vp9_pair(rgba: &[u8], size: (u32, u32), index: u64, hints: &priors::Priors) -> Option<Planes<u8>> {
    let (w, h) = size;
    if hints.index != index || hints.size != size || !matches!(hints.repeated_rows, Some(priors::Confidence::Sampled)) {
        return None;
    }
    if w == 0 || h < 4 || !h.is_multiple_of(2) {
        return None;
    }
    let pair = (w as usize).checked_mul(8)?;
    let count = h as usize / 2;
    if pair.checked_mul(count)? != rgba.len() {
        return None;
    }
    let (first, rest) = rgba.split_at(pair);
    if !rest.chunks_exact(pair).all(|rows| rows == first) {
        return None;
    }
    let p = rgba_to_yuv420_mean(first, w as usize, 2);
    Some(Planes { y: p.y.repeat(count), u: p.u.repeat(count), v: p.v.repeat(count) })
}

/// Consume only complete colour/coverage pairs on the original key grid.
/// Never credit a batch truncated by a missing cached packet.
fn cached_vp9(
    tracks: &vp9::Tracks,
    rate: FrameRate,
    packets: &mut [effectcraft_render::disk_cache::EncodedPacket],
    start: u64,
    range: std::ops::Range<u64>,
) -> Result<Vec<Frame>> {
    let count = 1 + usize::from(tracks.alpha.is_some());
    let invalid = || ExportError::Encode("incomplete or unsynchronised cached VP9 group".into());
    let position = |k: u64| usize::try_from(k.checked_sub(start)?).ok()?.checked_mul(count);
    let from = position(range.start).ok_or_else(invalid)?;
    let to = position(range.end).ok_or_else(invalid)?;
    let batch = packets.get_mut(from..to).ok_or_else(invalid)?;
    range
        .zip(batch.chunks_exact_mut(count))
        .map(|(k, pair)| {
            let key = k.is_multiple_of(u64::from(tracks.color.keyframe_interval));
            if pair.iter().any(|packet| packet.key != key || packet.data.is_empty()) {
                return Err(invalid());
            }
            let (color, rest) = pair.split_first_mut().ok_or_else(invalid)?;
            Ok(Frame {
                ms: frame_ms(rate, k),
                track: 1,
                key,
                prev_ms: (k > 0).then(|| frame_ms(rate, k - 1)),
                data: std::mem::take(&mut color.data),
                alpha: rest.first_mut().map(|a| std::mem::take(&mut a.data)),
                discard_ns: 0,
            })
        })
        .collect()
}

pub(crate) async fn webm(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let alpha = job.output.channels == Channels::Rgba;
    let colour_channels = if job.output.channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb };
    let quality = job.output.quality.clamp(1, 100);
    let fps = rate.as_f64().max(1.0);
    let cfg = craft_video::vp9::EncoderConfig {
        width: w,
        height: h,
        quality,
        full_range: false,
        keyframe_interval: job.output.keyint(fps),
        target_kbps: job.output.webm_bitrate.then_some(job.output.bitrate_kbps.max(50)),
        frame_rate: fps,
        loop_filter: true,
    };
    let lossless_alpha = alpha && std::env::var("EFFECTCRAFT_VP9_LOSSLESS_ALPHA").is_ok_and(|v| v == "1");
    let window = crate::admission::admit(job, comp, st.total);
    let can_retain = !cfg!(target_arch = "wasm32") && !window.limited();
    let screen = can_retain && std::env::var("EFFECTCRAFT_VP9_SCREEN").is_ok_and(|v| v == "1");
    let tracks = vp9::Tracks::new(cfg, alpha, lossless_alpha, screen);
    let cfg = &tracks.color;
    if lossless_alpha {
        log::debug!(target: "effectcraft_export", "WebM VP9 lossless alpha outside colour bitrate target");
    }
    let reuse = can_retain && std::env::var("EFFECTCRAFT_VP9_HOLDS").is_ok_and(|v| v == "1");
    let shared = can_retain && crate::switch::Exact::Vp9Shared.on_or(true);
    let new_gops = |frames| crate::gop::Gops::new(job, cfg.keyframe_interval, w, h, frames, || Ok(Vp9Pair::new(&tracks, reuse, shared)));
    let mut gops = new_gops(0..st.total)?;
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, span_start, span_end)?;
    let with_audio = audio.enabled();
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = audio.duration_ms(rate, total);

    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    // The conversion (`Yuv420`) is BT.709 whatever the output space, and the
    // bitstream says `CS_BT_709`, so this track says matrix 1 too.
    let codes = Codes { matrix: 1, ..output_codes(&job.project.settings, job.output.channels) };
    let v = video_track("V_VP9", None, rate, w, h, alpha, codes);
    let (head, size_pos, seg_start) = webm_head(duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, frames: &mut Vec<Frame>, finish: bool| {
        audio.until(job, until, finish, |ms, data, discard_ns| frames.push(Frame { ms, track: 2, key: true, prev_ms: None, data, alpha: None, discard_ns }))
    };

    let mut frames = Vec::new();
    let channels = if alpha { Channels::Rgba } else { colour_channels };
    // The byte input may also arrive as a GPU-packed colour and coverage pair.
    // Share one neutral chroma plane across both channels and all packed frames.
    let neutral = std::sync::OnceLock::new();
    let chroma = || neutral.get_or_init(|| vec![128u8; w.div_ceil(2) as usize * h.div_ceil(2) as usize]);
    let input = if alpha { Input::Rgba8 } else { Input::Yuv420(Codes420::EightMean.into()) };
    let packed = gops.parallel() && job.gpu_gop_planes();
    // Probe only when the actual worker can use immutable planes. A
    // subsequent run has the same tracks and key interval as this one.
    #[cfg(not(target_arch = "wasm32"))]
    let admitted = gops.encoders().first().is_some_and(|p| p.shared.is_some());
    #[cfg(target_arch = "wasm32")]
    let admitted = false;
    let certify = admitted && channels == Channels::Rgb && crate::switch::Exact::Holds.on_or(true);
    log::debug!(
        target: "effectcraft_export",
        "WebM VP9 parallel={} packed={packed} shared={admitted} certify_rgb={certify} limited={} screen={} bitrate={} interval={}",
        gops.parallel(),
        window.limited(),
        tracks.screen,
        cfg.target_kbps.is_some(),
        cfg.keyframe_interval
    );
    let render = |ks| job.vp9_gop_frames(comp, ks, (channels, w, h), input, packed, certify);
    let held = crate::pipeline::Held::new();
    let batch_frames = |ks| job.movie_frames(comp, ks, &held, (channels, w, h), input);
    // The colour and alpha VP9 streams of frame `k`, side by side.
    // Under pressure keep VP9 scratch on the calling thread: no colour/alpha join.
    let limited = window.limited();
    let producer = priors::Producer::new(job, comp, (w, h));
    let submit = |color_enc: &mut vp9::Lane, alpha_enc: &mut Option<vp9::Lane>, px: &Pixels, k: u64| -> Result<Frame> {
        let hints = producer.as_ref().and_then(|producer| producer.for_frame(px, k));
        if hints.as_ref().is_some_and(|h| h.source.is_some()) {
            log::debug!(target: "effectcraft_export", "WebM VP9 scene prior index={k} declined=unsupported");
        }
        let mut planes = |p: &Planes<u8>| color_enc.encode(&p.y, &p.u, &p.v);
        let (color, a) = match px {
            Pixels::Vp9Alpha(p, a) if alpha => {
                let Some(ea) = alpha_enc.as_mut() else { return Err(planes_mismatch()) };
                let c = chroma();
                let mut encode_alpha = || Some(ea.encode(a, c, c));
                if limited { (planes(p), encode_alpha()) } else { rayon::join(|| planes(p), encode_alpha) }
            }
            Pixels::Yuv420(_, Frame420::Bits8(p)) if !alpha => (planes(p), None),
            Pixels::Held420(frame) if !alpha => {
                let Frame420::Bits8(p) = frame.as_ref() else { return Err(planes_mismatch()) };
                (planes(p), None)
            }
            Pixels::Rgba(px) => {
                let mut encode_color = || {
                    if let Some(hints) = hints.as_ref().filter(|hint| hint.repeated_rows.is_some()) {
                        if let Some(p) = repeated_vp9_pair(px, (w, h), k, hints) {
                            log::debug!(target: "effectcraft_export", "WebM VP9 colour index={k} converted_rows=2 verified_rows={h}");
                            return planes(&p);
                        }
                        log::debug!(target: "effectcraft_export", "WebM VP9 row prior index={k} declined=unverified");
                    }
                    planes(&rgba_to_yuv420_mean(px, w as usize, h as usize))
                };
                let mut encode_alpha = || alpha_enc.as_mut().map(|ea| ea.encode_coverage(px, chroma()));
                if limited || !alpha { (encode_color(), encode_alpha()) } else { rayon::join(encode_color, encode_alpha) }
            }
            _ => return Err(planes_mismatch()),
        };
        let color = color?;
        let coverage = a.transpose()?;
        tracks.validate(k, &color, coverage.as_ref())?;
        let a = coverage.map(|packet| packet.data);
        Ok(Frame { ms: frame_ms(k), track: 1, key: color.key, prev_ms: (k > 0).then(|| frame_ms(k - 1)), data: color.data, alpha: a, discard_ns: 0 })
    };
    let encode_frame = |pair: &mut Vp9Pair, px: &Pixels, _serial: Option<&std::sync::Arc<Pixels>>, k: u64| {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(shared) = &mut pair.shared {
            return shared.encode((&mut pair.color, &mut pair.alpha), (px, _serial), k, rate, |color, alpha| submit(color, alpha, px, k));
        }
        submit(&mut pair.color, &mut pair.alpha, px, k)
    };
    let beside = Beside::shared();
    let plan = StreamPlan::vp9(cfg, alpha, total);
    let stream = Stream::new(job, comp, plan, || tracks.description(&codes));
    let mut runs = Runs::new(stream.as_ref(), total, 1);
    runs.repeat(gops.encoders().len());
    let mut cycles = if can_retain && stream.is_none() && job.splice_replay {
        job.timed(Stage::Render, || vp9::cycles::Cycles::new(job, comp, total, &tracks))
    } else {
        None
    };
    let mut pending_replay = 0;
    let mut i = 0;
    let mut pixels = Vec::new();
    while i < total {
        let mut part = runs.next(i);
        let mut replay = None;
        if let Some(store) = &mut cycles
            && store.section(job, i, &mut part)?
        {
            replay = Some(store.replay(rate, i..window.movie_end(i, part.end))?);
        }
        let end = window.movie_end(i, part.end);
        if part.fresh && (part.start, part.end) != (0, total) {
            gops = new_gops(part.start..part.end)?;
        }
        // Parallel GOPs render their own frames; a single stream renders one batch ahead.
        let kept = part.unit.is_some() || replay.is_some();
        let parallel = gops.parallel() || kept;
        let encoded = if let Some(frames) = replay {
            pending_replay += end - i;
            st.advance(end - i)?;
            frames
        } else if let Some(unit) = part.unit {
            let frames = cached_vp9(&tracks, rate, &mut unit.packets, part.start, i..end)?;
            st.advance(end - i)?;
            frames
        } else if parallel {
            gops.batch(
                job,
                i..end,
                render,
                |encoders, px, k| {
                    let frame = encode_frame(encoders, px, None, k)?;
                    let bytes = frame.data.capacity() + frame.alpha.as_ref().map_or(0, Vec::capacity);
                    Ok((frame, bytes))
                },
                |n| st.advance(n),
            )
            .await?
        } else {
            // Keep the inter-frame encoder in order while rendering one batch ahead.
            let next_end = window.movie_end(end, part.end);
            if pixels.is_empty() {
                pixels = batch_frames((i..end).collect()).await;
            }
            let encoders = gops.first();
            let ready = std::mem::take(&mut pixels);
            let encode = || {
                job.timed(Stage::Encode, || {
                    ready.into_iter().enumerate().map(|(j, px)| encode_frame(encoders, &px, Some(&px), i + j as u64)).collect::<Result<Vec<_>>>()
                })
            };
            let (encoded, next) = job.beside(beside, batch_frames((end..next_end).collect()), encode).await?;
            pixels = next;
            encoded?
        };
        if let Some(store) = cycles.as_mut().filter(|_| !kept) {
            store.capture(job, i, &encoded);
        }
        if let Some(stream) = stream.as_ref().filter(|_| !kept) {
            for f in &encoded {
                stream.add(&f.data, f.alpha.as_deref(), f.key, 0, 0);
            }
            if end == part.end {
                stream.finish();
            }
        }
        frames.extend(encoded);
        if window.ends_group(end, total) {
            let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
            job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut frames, end >= total))?;
            job.timed(Stage::Write, || write_clusters(&mut file, &mut seg_len, &mut frames, Frame::packet))?;
            if pending_replay != 0 {
                job.wrote_replay(std::mem::take(&mut pending_replay));
            }
            frames.clear();
        }
        if !parallel {
            st.advance(end - i)?;
        }
        i = end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut frames, true))?;
        if !frames.is_empty() {
            job.timed(Stage::Write, || write_clusters(&mut file, &mut seg_len, &mut frames, Frame::packet))?;
        }
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}

// audio-only outputs

/// No samples allocated for a proven gap. PCM zero has the same all-zero
/// representation at each supported depth, in both byte orders.
pub(crate) struct PcmBlock {
    frames: usize,
    samples: Option<Vec<f32>>,
    folded: std::cell::OnceCell<Vec<f32>>,
}

impl PcmBlock {
    fn read(job: &Cx, sample: i64, frames: usize, rate: u32, channels: u8) -> Self {
        let t = Tick::from_units(sample, i64::from(rate));
        let t = if t.to_units_floor(i64::from(rate)) < sample { Tick(t.0.saturating_add(1)) } else { t };
        let empty = effectcraft_render::audio::empty_audio_span(&job.project, job.comp, t, frames, rate);
        let samples = (!empty).then(|| mix_channels(job, t, frames, rate, channels));
        Self { frames, samples, folded: std::cell::OnceCell::new() }
    }

    fn pack(&self, channels: u8, format: AudioFormat, big_endian: bool) -> Vec<u8> {
        let Some(source) = &self.samples else {
            return vec![0; self.frames * usize::from(channels) * usize::from(bytes_per_sample(format))];
        };
        let source = if channels == 1 && source.len() != self.frames { self.folded.get_or_init(|| mono(source).collect()) } else { source };
        pcm_bytes(source, format, big_endian)
    }
}

/// Owned by the queue job. Only the normal audio writer advances the clock.
pub(crate) trait PcmOutputs {
    fn open(&mut self, job: &Cx, comp: &Comp, samples: u64, total: u64);
    fn encode(&mut self, job: &Cx, block: &PcmBlock) -> Result<Vec<u8>>;
    fn finish(&mut self);
}

fn bytes_per_sample(fmt: AudioFormat) -> u16 {
    match fmt {
        AudioFormat::S16 => 2,
        AudioFormat::S24 => 3,
        AudioFormat::F32 => 4,
    }
}

/// The header of a WAV or AIFF file holding `frames` frames: plain RIFF up to 4 GiB, RF64 past it,
/// and an error for an AIFF past 4 GiB, which has no 64-bit form.
fn audio_header(aiff: bool, channels: u16, sr: u32, fmt: AudioFormat, frames: u64) -> Result<Vec<u8>> {
    let bytes_per_sample = bytes_per_sample(fmt);
    let block_align = channels * bytes_per_sample;
    let data = frames * u64::from(block_align);
    let format = match fmt {
        AudioFormat::S16 => pcm_export::SampleFormat::Int16,
        AudioFormat::S24 => pcm_export::SampleFormat::Int24,
        AudioFormat::F32 => pcm_export::SampleFormat::Float32,
    };
    // "WAVE" + 16-byte `fmt ` chunk + data chunk header + padded samples.
    let float_riff = 36 + data + data % 2;
    if aiff || fmt != AudioFormat::F32 || float_riff > u64::from(u32::MAX) {
        // 32-bit float AIFF is AIFF-C `fl32`. A float WAV past 4 GiB is RF64 (with `cbSize` and `fact`).
        let container = if aiff { pcm_export::PcmContainer::Aiff } else { pcm_export::PcmContainer::Wav };
        return pcm_export::header(container, channels, sr, format, frames).map_err(ExportError::Encode);
    }
    // WAVE_FORMAT_IEEE_FLOAT (3) with the plain 16-byte `fmt ` chunk (no cbSize, no `fact`).
    let mut out = vec![];
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(float_riff as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&(bytes_per_sample * 8).to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    Ok(out)
}

/// WAV or AIFF: the comp's audio over the render span (Audio Output: sample rate, mono/stereo,
/// 16/24-bit integer or 32-bit float; plain AIFF has no float, so 32-bit float is AIFF-C `fl32`).
pub(crate) fn audio_file(job: &Cx, comp: &Comp, aiff: bool, st: &mut State, mut batch: Option<&mut dyn PcmOutputs>) -> Result<Report> {
    let sr = job.output.audio_sample_rate.clamp(8_000, 192_000);
    let channels = if job.output.audio_channels == 1 { 1u16 } else { 2 };
    let fmt = job.output.audio_format;
    let bytes_per_sample = bytes_per_sample(fmt);
    let (span_start, span_end) = job.settings.span(comp);
    let start = span_start.to_units_floor(sr as i64);
    let end = span_end.to_units_floor(sr as i64);
    // Use the full sample count even on a 32-bit browser. Only a single
    // block needs to fit in usize.
    let frames = (end - start).max(0) as u64;
    let header = audio_header(aiff, channels, sr, fmt, frames)?;
    #[cfg(not(target_arch = "wasm32"))]
    let mut normalization = loudness::Normalization::prepare(job, st, start, frames)?;
    let data = frames * u64::from(channels * bytes_per_sample);
    let size = header.len() as u64 + data + data % 2;
    let streaming = job.sink.is_some() || job.options.strict_footage;
    // A streamed file is opened before mixing, so like a movie it picks its storage once, at
    // creation: the quota is not asked again during mixing. Buffering until after mixing would
    // hold the whole PCM file in memory; only the deferred desktop branch below re-places it.
    let mut path = if streaming { job.place(job.path, size) } else { String::new() };
    // Sinks and strict file replacements are private until success. An
    // ordinary desktop export must not truncate an existing file on cancel.
    let mut file = if streaming {
        let file = job.timed(Stage::Write, || job.create(&path))?;
        file.check_size(size)?;
        Some(file)
    } else {
        None
    };
    let mut deferred = Vec::new();
    let writer: &mut dyn Write = match &mut file {
        Some(out) => out,
        None => &mut deferred,
    };
    let mut write = |bytes: &[u8]| job.timed(Stage::Write, || writer.write_all(bytes).map_err(io));
    write(&header)?;
    if let Some(outputs) = &mut batch {
        job.timed(Stage::Write, || outputs.open(job, comp, frames, st.total));
    }
    // Mix in one-second blocks, reporting progress in frames.
    let mut done = 0u64;
    let mut reported = 0u64;
    while done < frames {
        if job.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        let k = u64::from(sr).min(frames - done);
        let sample = start + done as i64;
        let input = if batch.is_some() { 2 } else { channels as u8 };
        let block = job.timed(Stage::Audio, || -> Result<PcmBlock> {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(level) = &mut normalization {
                return level.next(job, sample, k as usize);
            }
            Ok(PcmBlock::read(job, sample, k as usize, sr, input))
        })?;
        let pcm = if let Some(outputs) = &mut batch {
            outputs.encode(job, &block)?
        } else {
            job.timed(Stage::Audio, || block.pack(channels as u8, fmt, aiff))
        };
        write(&pcm)?;
        done += k;
        let now = (u128::from(done) * u128::from(st.total) / u128::from(frames)) as u64;
        if now > reported {
            st.advance(now - reported)?;
            reported = now;
        }
    }
    if reported < st.total {
        st.advance(st.total - reported)?;
    }
    if data % 2 == 1 {
        write(&[0])?;
    }
    let bytes = job.timed(Stage::Write, || {
        if let Some(outputs) = batch {
            outputs.finish();
        }
        if let Some(file) = file {
            file.finish()
        } else {
            // Space may have changed during mixing. Check only when ready to write.
            path = job.place(job.path, size);
            job.write_frame(&path, &deferred)
        }
    })?;
    Ok(Report { path, frames: 0, width: 0, height: 0, seconds: 0.0, bytes, audio: true, log: None, overflow: vec![], timing: Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn declined_ladder_mix_does_not_advance_opus_history() {
        use effectcraft_project::render_queue::OutputFormat;

        let tick = |n: i64| Tick::from_units(n, i64::from(OPUS_RATE));
        let frame = opus::Encoder::FRAME_SIZE as i64;
        let start = 17;
        let split = start + frame + 13;
        let end = split + frame;
        let mut output = OutputModule::for_format(OutputFormat::WebM);
        output.audio_channels = 2;
        let make = || OpusTrack { enc: Some(opus_encoder(&output).unwrap()), cursor: start, end, pcm: vec![], packets: 0 };
        let mut shared = make();
        let mut direct = make();
        let mut got = Vec::new();
        let mut expected = Vec::new();
        for (from, to, last) in [(start, split, false), (split, end, true)] {
            let stereo: Vec<_> = (from..to).flat_map(|i| [(i % 31) as f32 / 32.0, -(i % 17) as f32 / 32.0]).collect();
            direct.pcm.extend_from_slice(&stereo);
            direct.encode_ready(last, &mut |ms, data, trim| expected.push((ms, data, trim))).unwrap();

            let mut mix = OpusMix { first: Some((tick(from - 1), stereo)) };
            let mut collect = |ms, data, trim| got.push((ms, data, trim));
            assert!(shared.encode_shared(&mix, tick(to), last, &mut collect).is_none());
            mix.first.as_mut().unwrap().0 = tick(from);
            assert!(shared.encode_shared(&mix, tick(to - 1), false, &mut collect).is_none());
            shared.encode_shared(&mix, tick(to), last, &mut collect).unwrap().unwrap();
        }
        assert!(expected.last().is_some_and(|p| p.2 > 0));
        assert_eq!(got, expected);
    }

    #[test]
    fn opus_tail_survives_a_cluster_boundary_and_an_empty_last_mix() {
        use craft_media::matroska::{Demuxer, open};
        use effectcraft_project::render_queue::{AudioOutput, OpusApplication, OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{ItemKind, Project};

        let rate = FrameRate::FPS_29_97;
        let mut project = Project::default();
        let comp = Comp::new(16, 16, rate, Tick::from_seconds_f64(1.0));
        let comp = project.add_item("Audio", Default::default(), None, ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let video = video_track("V_VP9", None, rate, 16, 16, false, Codes { matrix: 1, transfer: 1, primaries: 1 });
        let tick = |n: usize| Tick::from_units(n as i64, i64::from(OPUS_RATE));
        let frame = opus::Encoder::FRAME_SIZE;
        for (channels, kbps, app) in [(1, 16, OpusApplication::Voip), (2, 192, OpusApplication::Audio)] {
            let output = OutputModule {
                audio: AudioOutput::On,
                audio_channels: channels,
                audio_sample_rate: 44_100,
                audio_format: AudioFormat::S24,
                opus_bitrate_kbps: kbps,
                opus_application: app,
                ..OutputModule::for_format(OutputFormat::WebM)
            };
            let job = crate::Job {
                project: &project,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp,
                settings: &settings,
                output: &output,
                path: "tail.webm",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let delay = usize::from(opus_encoder(cx.output).unwrap().pre_skip());
            let first = 17;
            assert!(!OpusTrack::new(&cx, tick(first), tick(first) + Tick(1)).unwrap().enabled());
            for count in [1, frame - delay - 1, frame - delay, frame - delay + 1, frame, 2 * frame + 1] {
                let end = tick(first + count);
                let mut audio = OpusTrack::new(&cx, tick(first), end).unwrap();
                let (mut bytes, patch, start) = webm_head(audio.duration_ms(rate, 1), &video, &audio);
                let mut len = bytes.len() as u64 - start;
                for (until, finish) in [(tick(first + count.min(frame)), false), (end, true)] {
                    let mut frames = vec![];
                    audio
                        .until(&cx, until, finish, |ms, data, discard_ns| {
                            frames.push(Frame { ms, track: 2, key: true, prev_ms: None, data, alpha: None, discard_ns })
                        })
                        .unwrap();
                    if !frames.is_empty() {
                        write_clusters(&mut bytes, &mut len, &mut frames, Frame::packet).unwrap();
                    }
                }
                assert_eq!(bytes.len() as u64, start + len);
                bytes[patch as usize..start as usize].copy_from_slice(&cluster::segment_size(len).unwrap());
                let movie = open(bytes.as_slice()).unwrap();
                let track = &movie.tracks[1];
                let sound = track.audio.as_ref().unwrap();
                assert_eq!(sound.sampling_frequency, f64::from(OPUS_RATE));
                assert_eq!(sound.channels, u64::from(channels));
                assert_eq!(sound.bit_depth, None);
                let mut decoder = craft_audio::opus::Decoder::new(&track.codec_private).unwrap();
                decoder.set_trim_pre_skip(true);
                let packets = Demuxer::from_slice(&bytes).unwrap().map(|p| p.unwrap()).collect::<Vec<_>>();
                assert_eq!(packets.len(), (count + delay).div_ceil(frame));
                let mut decoded = 0;
                for (i, packet) in packets.iter().enumerate() {
                    assert_eq!(packet.pts_ns + track.codec_delay_ns as i64, i as i64 * 20_000_000);
                    if i + 1 < packets.len() {
                        assert_eq!(packet.discard_padding_ns, None);
                    }
                    decoded += decoder.decode(Some(&packet.data)).unwrap()[0].len();
                }
                let discard = packets.last().unwrap().discard_padding_ns.unwrap_or(0);
                assert_eq!(decoded - ((discard * i64::from(OPUS_RATE) + 500_000_000) / 1_000_000_000) as usize, count);
                let expected_ms = (1000.0 / rate.as_f64()).max(count as f64 / 48.0);
                assert!((movie.info.duration.unwrap() - expected_ms).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn cached_alpha_holds_survive_cluster_and_key_boundaries() {
        use craft_video::vp9::{EncoderConfig, decode::Decoder};
        use effectcraft_render::disk_cache::EncodedPacket;

        let cfg = EncoderConfig { width: 16, height: 16, quality: 70, keyframe_interval: 4, ..Default::default() };
        let tracks = vp9::Tracks::new(cfg, true, true, true);
        let mut color = vp9::Lane::new(&tracks.color, false, true);
        let mut alpha = vp9::Lane::new(tracks.alpha.as_ref().unwrap(), false, true);
        let rate = FrameRate::FPS_29_97;
        let matte = |k| if k < 3 { 255 } else { 37 };
        let mut packets = Vec::new();
        for k in 0..7 {
            let c = [128; 64];
            let rgb = color.encode(&[40 + k as u8; 256], &c, &c).unwrap();
            let a = alpha.encode(&[matte(k); 256], &c, &c).unwrap();
            tracks.validate(k, &rgb, Some(&a)).unwrap();
            for frame in [rgb, a] {
                packets.push(EncodedPacket { key: frame.key, data: frame.data, offset: 0, after: 0 });
            }
        }
        assert!(cached_vp9(&tracks, rate, &mut packets[..13], 0, 0..7).is_err());
        packets[9].key = false;
        assert!(cached_vp9(&tracks, rate, &mut packets, 0, 4..7).is_err());
        packets[9].key = true;
        let audio = OpusTrack { enc: None, cursor: 0, end: 0, pcm: vec![], packets: 0 };
        let video = video_track("V_VP9", None, rate, 16, 16, true, Codes { matrix: 1, transfer: 1, primaries: 1 });
        let (mut bytes, patch, start) = webm_head(frame_ms(rate, 7) as f64, &video, &audio);
        let mut len = bytes.len() as u64 - start;
        for range in [0..2, 2..5, 5..7] {
            let mut frames = cached_vp9(&tracks, rate, &mut packets, 0, range).unwrap();
            write_clusters(&mut bytes, &mut len, &mut frames, Frame::packet).unwrap();
        }
        bytes[patch as usize..start as usize].copy_from_slice(&cluster::segment_size(len).unwrap());
        let movie = craft_media::matroska::open(bytes.as_slice()).unwrap();
        let samples = &movie.tracks[0].samples;
        assert_eq!(samples.len(), 7);
        let mut decoder = Decoder::with_threads(1);
        for (i, sample) in samples.iter().enumerate() {
            assert_eq!(sample.pts, frame_ms(rate, i as u64));
            assert_eq!(sample.keyframe, i % 4 == 0);
            if sample.keyframe {
                decoder = Decoder::with_threads(1);
            }
            let (offset, size) = sample.addition.unwrap();
            let data = &bytes[offset as usize..offset as usize + size as usize];
            let pictures = decoder.decode(data, sample.pts).unwrap();
            let [picture] = pictures.as_slice() else { panic!("expected one timed matte") };
            assert_eq!(picture.pts, sample.pts);
            assert!(picture.y.as_u8().unwrap().chunks(picture.y_stride).take(16).all(|row| row[..16] == [matte(i as u64); 16]));
        }
        assert!(decoder.stats().show_existing > 0);
    }

    #[test]
    fn vp9_pair_reuse_requires_a_complete_match_even_outside_the_probe() {
        let size = (33, 6);
        let hints = priors::Priors { index: 7, size, source: None, repeated_rows: Some(priors::Confidence::Sampled), search: Vec::new() };
        let mut pair: Vec<u8> = (0..size.0 * 8).map(|i| i as u8).collect();
        // Same probe prefix, different colour at the odd right edge of the bottom row.
        pair.copy_within(..64, size.0 as usize * 4);
        let mut rgba = pair.repeat(3);
        let expected = rgba_to_yuv420_mean(&rgba, size.0 as usize, size.1 as usize);
        assert_eq!(repeated_vp9_pair(&rgba, size, 7, &hints), Some(expected));
        assert!(repeated_vp9_pair(&rgba, size, 8, &hints).is_none());
        assert!(repeated_vp9_pair(&rgba, (11, 18), 7, &hints).is_none());
        for offset in [1, 2] {
            let i = rgba.len() - offset;
            rgba[i] ^= 1;
            assert!(repeated_vp9_pair(&rgba, size, 7, &hints).is_none());
            rgba[i] ^= 1;
        }
    }

    /// The planes made on the render threads are those of craft-video's own conversion.
    #[test]
    fn vp9_planes_are_craft_videos() {
        let mut seed = 5u32;
        for (w, h) in [(256u32, 128u32), (33, 17), (2, 2), (1, 5), (6, 1)] {
            let rgba: Vec<u8> = (0..w * h * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            let p = rgba_to_yuv420_mean(&rgba, w as usize, h as usize);
            assert!((p.y, p.u, p.v) == craft_video::vp9::rgba_to_yuv420(&rgba, w, h, false), "{w}x{h}");
            let a: Vec<_> = rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
            let neutral = vec![128; w.div_ceil(2) as usize * h.div_ceil(2) as usize];
            assert_eq!((a, neutral.clone(), neutral), craft_video::vp9::alpha_to_yuv420(&rgba, w, h));
        }
    }

    #[test]
    fn vints_and_ids() {
        assert_eq!(vint(0), vec![0x80]);
        assert_eq!(vint(126), vec![0xFE]);
        assert_eq!(vint(127), vec![0x40, 0x7F]);
        assert_eq!(id_bytes(0xA3), vec![0xA3]);
        assert_eq!(id_bytes(EBML), vec![0x1A, 0x45, 0xDF, 0xA3]);
    }

    /// The 4 GiB edge of WAV and AIFF exports, from the header alone (no 4 GiB of samples). A
    /// RIFF size field is 32 bits: the largest float WAV whose RIFF size (36 bytes + the samples)
    /// fits stays RIFF, one frame more is RF64 with the 64-bit size in `ds64`. AIFF has no 64-bit
    /// form: its FORM size must fit, and one frame past that is an error. The FORM size is 46
    /// bytes + the samples for 16-bit AIFF (`AIFF`, an 18-byte COMM, SSND's offset and block size)
    /// and 84 bytes + the samples for 32-bit float, which is AIFF-C (`AIFC`, a 12-byte FVER chunk,
    /// a 44-byte COMM with `fl32` and its 22-byte name). Each is checked at its own edge.
    #[test]
    fn exports_past_4_gib_become_rf64_or_refuse_aiff() {
        let le32 = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let max = u64::from(u32::MAX);

        // 32-bit float stereo: 8 bytes a frame.
        let fits = (max - 36) / 8;
        let riff = audio_header(false, 2, 48_000, AudioFormat::F32, fits).unwrap();
        assert_eq!(&riff[..4], b"RIFF");
        assert_eq!(u64::from(le32(&riff, 4)), 36 + fits * 8);
        assert_eq!(u64::from(le32(&riff, riff.len() - 4)), fits * 8, "the data chunk size");
        let rf64 = audio_header(false, 2, 48_000, AudioFormat::F32, fits + 1).unwrap();
        assert_eq!(&rf64[..4], b"RF64");
        assert_eq!(&rf64[12..16], b"ds64");
        assert_eq!(u64::from_le_bytes(rf64[28..36].try_into().unwrap()), (fits + 1) * 8, "ds64 holds the data size");
        assert_eq!(le32(&rf64, rf64.len() - 4), u32::MAX, "the 32-bit data size defers to ds64");

        // Stereo AIFF: 16-bit is 4 bytes a frame, 32-bit float (AIFF-C) is 8.
        for (fmt, form_type, before, frame) in [(AudioFormat::S16, b"AIFF", 46, 4), (AudioFormat::F32, b"AIFC", 84, 8)] {
            let fits = (max - before) / frame;
            let aiff = audio_header(true, 2, 48_000, fmt, fits).unwrap();
            assert_eq!((&aiff[..4], &aiff[8..12]), (&b"FORM"[..], &form_type[..]));
            assert_eq!(u64::from(u32::from_be_bytes(aiff[4..8].try_into().unwrap())), before + fits * frame, "{fmt:?} FORM size");
            assert_eq!(aiff.len() as u64, 8 + before, "{fmt:?}: the FORM size counts every header byte after its own 8");
            let Err(ExportError::Encode(why)) = audio_header(true, 2, 48_000, fmt, fits + 1) else { panic!("a {fmt:?} AIFF past 4 GiB was written") };
            assert!(why.contains("WAV"), "the error points to WAV: {why}");
        }
    }
}
